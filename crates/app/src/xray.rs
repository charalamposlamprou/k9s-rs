//! Xray (`x`, `:xray`): how objects relate, as a tree, read again when one
//! of the objects changes and on `r`; no key changes anything.

use std::collections::HashMap;

use model::feed::{ObjectRef, Scope, XrayNode};
use model::kinds::KindInfo;

use crate::keys::{Code, Key};
use crate::{App, Effect, Id, TextKind, View, layout};

/// The kinds a tree is built from; Secrets are never listed.
const LINKED: [&str; 8] = [
    "pods",
    "replicasets",
    "services",
    "deployments",
    "statefulsets",
    "daemonsets",
    "jobs",
    "cronjobs",
];

const ARGO: &str = "argoproj.io";

/// What `enter` opens on a line: what it does in the kind's own table, or
/// the YAML of what has nothing under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opens {
    Logs,
    Containers,
    Pods,
    /// An Argo CD app's.
    Resources,
    Yaml,
}

impl Opens {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Opens::Logs => "Logs",
            Opens::Containers => "Containers",
            Opens::Pods => "Pods",
            Opens::Resources => "Resources",
            Opens::Yaml => "YAML",
        }
    }
}

#[derive(Debug, Clone)]
pub struct XrayView {
    pub id: Id,
    /// What was asked for: a kind, its namespace (`None`: all) and one
    /// object's name, or every object of the kind.
    pub kind: String,
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub nodes: Vec<XrayNode>,
    pub loading: bool,
    /// Why there is no tree at all.
    pub error: Option<String>,
    /// Why the tree shown isn't current: reading it again failed.
    pub stale: Option<String>,
    /// The `/` filter: matching lines and what they are under.
    pub filter: String,
    /// `ctrl-z`: unhealthy lines and what they are under.
    pub faults: bool,
    /// The cursor, an index into the shown lines.
    pub selected: usize,
    pub scroll: usize,
    /// Indices of the shown nodes, with each one's tree prefix (`│  ├─ `).
    shown: Vec<(usize, String)>,
}

impl XrayView {
    pub(crate) fn new(
        id: Id,
        kind: String,
        namespace: Option<String>,
        name: Option<String>,
    ) -> XrayView {
        XrayView {
            id,
            kind,
            namespace,
            name,
            nodes: vec![],
            loading: true,
            error: None,
            stale: None,
            filter: String::new(),
            faults: false,
            selected: 0,
            scroll: 0,
            shown: vec![],
        }
    }

    /// The shown lines: each node with its tree prefix.
    pub fn shown(&self) -> impl Iterator<Item = (&XrayNode, &str)> {
        self.shown.iter().map(|(i, prefix)| (&self.nodes[*i], prefix.as_str()))
    }

    pub fn shown_len(&self) -> usize {
        self.shown.len()
    }

    pub fn selected_node(&self) -> Option<&XrayNode> {
        self.shown.get(self.selected).map(|(i, _)| &self.nodes[*i])
    }

    /// What `enter` opens on the cursor's line; `None` on a note and on what
    /// is in another cluster.
    pub(crate) fn opens(&self) -> Option<Opens> {
        let node = self.selected_node()?;
        if node.kind.is_empty() || node.remote.is_some() {
            return None;
        }
        // A CRD may share a built-in kind's name (Knative has a Service).
        if !matches!(node.group.as_deref(), None | Some("" | "apps" | "batch" | ARGO)) {
            return Some(Opens::Yaml);
        }
        Some(match node.kind.as_str() {
            "Container" | "Init container" => Opens::Logs,
            "Pod" => Opens::Containers,
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" | "Service"
            | "Rollout" => Opens::Pods,
            "Application" => Opens::Resources,
            _ => Opens::Yaml,
        })
    }

    /// The cursor is on an app whose own tree this isn't.
    pub(crate) fn on_other_app(&self) -> bool {
        let is_root = self.name.is_some() && self.selected_node().is_some_and(|n| n.depth == 0);
        self.opens() == Some(Opens::Resources) && !is_root
    }

    /// The crumb's title: `xray(deployments/web)`.
    pub fn title(&self) -> String {
        let kind = self.kind.split('.').next().unwrap_or_default();
        match &self.name {
            Some(name) => format!("{kind}/{name}"),
            None => kind.to_string(),
        }
    }

    /// The tree, read the first time or again, in `rows` lines of screen.
    /// The cursor stays on its line and at its height on the screen; when
    /// its line is gone, on the nearest one above that is left.
    pub(crate) fn set_nodes(&mut self, nodes: Vec<XrayNode>, rows: usize) {
        let height = self.selected.saturating_sub(self.scroll);
        let before = self.shown_paths();
        self.nodes = nodes;
        self.loading = false;
        self.error = None;
        self.stale = None;
        self.refresh();
        let mut now = HashMap::new();
        for (i, path) in self.shown_paths().into_iter().enumerate() {
            now.entry(path).or_insert(i);
        }
        let cursor = before.iter().take(self.selected + 1).rev().find_map(|path| now.get(path));
        if let Some(&i) = cursor {
            self.selected = i;
        }
        let last = self.shown.len().saturating_sub(rows);
        // Never further than the last page, nor past the cursor.
        self.scroll = self.selected.saturating_sub(height).min(last);
        if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
    }

    /// Each shown line's place in the tree: what it is, under what it is.
    fn shown_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = Vec::with_capacity(self.nodes.len());
        let mut above: Vec<usize> = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            above.truncate(n.depth);
            let under = above.last().map_or("", |&a| paths[a].as_str());
            let namespace = n.namespace.as_deref().unwrap_or_default();
            let how = n.how.as_deref().unwrap_or_default();
            let group = n.group.as_deref().unwrap_or_default();
            paths.push(format!("{under}\n{} {group} {namespace}/{} {how}", n.kind, n.name));
            above.push(i);
        }
        self.shown.iter().map(|(i, _)| std::mem::take(&mut paths[*i])).collect()
    }

    pub(crate) fn set_filter(&mut self, text: &str) {
        self.filter = text.to_string();
        self.refresh();
    }

    /// Works out what is shown, and the prefixes.
    fn refresh(&mut self) {
        let needle = self.filter.to_lowercase();
        let wanted = |n: &XrayNode| {
            let text = format!("{} {} {}", n.kind, n.name, n.info).to_lowercase();
            (needle.is_empty() || text.contains(&needle)) && (!self.faults || n.health.is_fault())
        };
        // A node is kept if it matches, or something under it does.
        let mut keep = vec![self.filter.is_empty() && !self.faults; self.nodes.len()];
        if !keep.first().copied().unwrap_or(true) {
            let mut path: Vec<usize> = Vec::new();
            for (i, n) in self.nodes.iter().enumerate() {
                path.truncate(n.depth);
                if wanted(n) {
                    keep[i] = true;
                    for &a in &path {
                        keep[a] = true;
                    }
                }
                path.push(i);
            }
        }
        let kept: Vec<usize> = (0..self.nodes.len()).filter(|&i| keep[i]).collect();
        // A node is a last child if no later kept node at its depth comes
        // before one shallower.
        let last: Vec<bool> = kept
            .iter()
            .enumerate()
            .map(|(p, &i)| {
                let d = self.nodes[i].depth;
                kept[p + 1..].iter().map(|&j| self.nodes[j].depth).find(|&dj| dj <= d) != Some(d)
            })
            .collect();
        let mut open: Vec<bool> = Vec::new();
        self.shown = kept
            .iter()
            .enumerate()
            .map(|(p, &i)| {
                let d = self.nodes[i].depth;
                open.truncate(d);
                let mut prefix = String::new();
                if d > 0 {
                    for &more in open.iter().skip(1) {
                        prefix.push_str(if more { "│  " } else { "   " });
                    }
                    prefix.push_str(if last[p] { "└─ " } else { "├─ " });
                }
                open.push(!last[p]);
                (i, prefix)
            })
            .collect();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
    }

    /// The pod a line belongs to: itself, or the pod above a container or
    /// what a container uses.
    fn pod_of(&self) -> Option<(&XrayNode, Option<String>)> {
        let (index, _) = self.shown.get(self.selected)?;
        let node = &self.nodes[*index];
        if node.kind == "Pod" {
            return Some((node, None));
        }
        let mut container = None;
        for n in self.nodes[..=*index].iter().rev() {
            if n.depth >= node.depth && !std::ptr::eq(n, node) {
                continue;
            }
            match n.kind.as_str() {
                "Container" | "Init container" if container.is_none() => {
                    container = Some(n.name.clone())
                }
                "Pod" => return Some((n, container)),
                _ if n.depth < node.depth => return None,
                _ => {}
            }
        }
        None
    }

    /// The containers listed under a pod.
    fn containers_of(&self, pod: &XrayNode) -> Vec<String> {
        let start = self.nodes.iter().position(|n| std::ptr::eq(n, pod)).unwrap_or(0);
        self.nodes[start + 1..]
            .iter()
            .take_while(|n| n.depth > pod.depth)
            .filter(|n| n.kind == "Container" && n.depth == pod.depth + 1)
            .map(|n| n.name.clone())
            .collect()
    }
}

impl App {
    /// `x` on a row: its tree.
    pub(crate) fn open_xray_row(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        if !xray_kind(&kind.plural, &kind.group) {
            return vec![];
        }
        let (kind, ns, name) = (kind.qualified(), row.namespace.clone(), row.name.clone());
        let deploys_to = row.deploys_to.clone();
        self.push_xray(kind, ns, Some(name), deploys_to)
    }

    /// `:xray <kind> [<namespace>|all]`.
    pub(crate) fn xray_command(&mut self, kind: Option<&str>, scope: Option<&str>) -> Vec<Effect> {
        let Some(kind) = kind else {
            self.flash_warn("xray what? :xray <kind> [namespace|all], e.g. :xray deploy".into());
            return vec![];
        };
        let Some(info) = self.registry.resolve(kind).cloned() else {
            self.flash_error(format!("no kind named {kind:?}"));
            return vec![];
        };
        if !xray_kind(&info.plural, &info.group) {
            self.flash_warn(format!("no xray for {}", info.plural));
            return vec![];
        }
        let namespace = match scope {
            Some("all" | "-A") => None,
            Some(ns) => Some(ns.to_string()),
            // Argo CD keeps its apps in a namespace of its own, not where
            // they deploy.
            None if info.group == ARGO && info.plural == "applications" => None,
            None => self.namespace.clone(),
        };
        self.push_xray(info.qualified(), namespace, None, None)
    }

    /// `deploys_to`: the namespace an app deploys into, if known.
    fn push_xray(
        &mut self,
        kind: String,
        namespace: Option<String>,
        name: Option<String>,
        deploys_to: Option<String>,
    ) -> Vec<Effect> {
        let id = self.next_id();
        let find = |name: &str| self.registry.kinds().iter().find(|k| k.group_matches(name));
        let argo =
            |name: &str| self.registry.kinds().iter().find(|k| k.group == ARGO && k.plural == name);
        let scope = Scope { namespace: namespace.clone(), ..Scope::default() };
        let is_app = argo("applications").is_some_and(|k| k.qualified() == kind);
        // An app's workloads are in the namespaces its status names, which
        // only the read knows: what it deploys into is watched, the rest
        // read again every so often.
        let linked = match (is_app, deploys_to) {
            (false, _) => Some(scope.clone()),
            (true, None) => None,
            (true, to) => Some(Scope { namespace: to, ..Scope::default() }),
        };
        let mut watches = Vec::new();
        let mut partial = is_app;
        if let Some(linked) = linked {
            watches.extend(LINKED.iter().filter_map(|k| Some((find(k)?.clone(), linked.clone()))));
            partial |= watches.len() < LINKED.len();
            watches.extend(argo("rollouts").map(|k| (k.clone(), linked)));
        }
        // What the tree starts from, when that isn't one of them.
        if !watches.iter().any(|(k, _)| k.qualified() == kind) {
            let root = if is_app { argo("applications") } else { find(&kind) };
            match root.filter(|_| kind != "secrets") {
                Some(k) => {
                    let fields = name.as_ref().map(|n| format!("metadata.name={n}"));
                    watches.push((k.clone(), Scope { fields, ..scope }));
                }
                None => partial = true,
            }
        }
        self.stack.push(View::Xray(XrayView::new(id, kind, namespace, name)));
        self.follow(watches, partial)
    }

    pub(crate) fn xray_event(&mut self, id: Id, result: Result<Vec<XrayNode>, String>) {
        self.follow_answered(id, result.is_ok());
        let rows = layout::body_inner_rows(self.height, self.chrome(), false) as usize;
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Xray(x) if x.id == id => Some(x),
            _ => None,
        }) else {
            return;
        };
        match result {
            Ok(nodes) => view.set_nodes(nodes, rows.max(1)),
            Err(e) if view.loading || view.error.is_some() => {
                view.loading = false;
                view.error = Some(e);
            }
            // The tree stays, marked as not current.
            Err(e) => view.stale = Some(e),
        }
    }

    pub(crate) fn xray_key(&mut self, key: Key) -> Vec<Effect> {
        let rows = layout::body_inner_rows(self.height, self.chrome(), false) as usize;
        let Some(View::Xray(view)) = self.stack.last_mut() else { return vec![] };
        let last = view.shown_len().saturating_sub(1);
        let moved = |v: &mut XrayView, to: usize| {
            v.selected = to.min(last);
            if v.selected < v.scroll {
                v.scroll = v.selected;
            } else if v.selected >= v.scroll + rows {
                v.scroll = v.selected + 1 - rows;
            }
        };
        let opens = matches!(
            (key.code, key.ctrl),
            (Code::Enter, _) | (Code::Char('d' | 'y' | 'X' | 'x' | 'l'), false)
        );
        // An object of that name here would be another one.
        if let Some(n) = view.selected_node().filter(|_| opens)
            && let Some(cluster) = &n.remote
        {
            let path = match &n.namespace {
                Some(ns) => format!("{} {ns}/{}", n.kind, n.name),
                None => format!("{} {}", n.kind, n.name),
            };
            let why = format!("{path} is in cluster {cluster}: not opened here");
            self.flash_warn(why);
            return vec![];
        }
        match (key.code, key.ctrl) {
            (Code::Up, _) | (Code::Char('k'), false) => {
                moved(view, view.selected.saturating_sub(1))
            }
            (Code::Down, _) | (Code::Char('j'), false) => moved(view, view.selected + 1),
            (Code::PageUp, _) | (Code::Char('b'), true) => {
                moved(view, view.selected.saturating_sub(rows))
            }
            (Code::PageDown, _) | (Code::Char('f'), true) => moved(view, view.selected + rows),
            (Code::Home, _) | (Code::Char('g'), false) => moved(view, 0),
            (Code::End, _) | (Code::Char('G'), false) => moved(view, last),
            (Code::Char('z'), true) => {
                view.faults = !view.faults;
                view.refresh();
            }
            (Code::Char('r'), false) => return self.follow_now(),
            (Code::Enter, _) => return self.xray_enter(),
            (Code::Char('d'), false) => return self.xray_text(TextKind::Describe),
            (Code::Char('y'), false) => return self.xray_text(TextKind::Yaml),
            (Code::Char('X'), false) => return self.xray_text(TextKind::Explain),
            (Code::Char('x'), false) if view.on_other_app() => {
                let Some(node) = view.selected_node() else { return vec![] };
                let (ns, name) = (node.namespace.clone(), node.name.clone());
                return self.push_xray(format!("applications.{ARGO}"), ns, Some(name), None);
            }
            (Code::Char('l'), false) => return self.xray_logs(),
            (Code::Esc, _) if !view.filter.is_empty() => view.set_filter(""),
            (Code::Esc, _) if view.faults => {
                view.faults = false;
                view.refresh();
            }
            (Code::Esc, _) => return self.pop(),
            _ => {}
        }
        vec![]
    }

    fn xray_enter(&mut self) -> Vec<Effect> {
        let Some(View::Xray(view)) = self.stack.last() else { return vec![] };
        let (Some(opens), Some(node)) = (view.opens(), view.selected_node()) else {
            return vec![];
        };
        let (namespace, name) = (node.namespace.clone(), node.name.clone());
        match opens {
            Opens::Logs => self.xray_logs(),
            Opens::Containers => self.ask_containers_of(
                namespace.unwrap_or_default(),
                name,
                crate::ContainerUse::List,
            ),
            Opens::Pods => match self.xray_node_kind(node).cloned() {
                Some(kind) => self.open_pods_of(&kind, namespace, name),
                None => vec![],
            },
            Opens::Resources => {
                let kind = format!("applications.{ARGO}");
                self.open_app_resources(ObjectRef { kind, namespace, name })
            }
            Opens::Yaml => self.xray_text(TextKind::Yaml),
        }
    }

    /// The kind of a line, as the cluster serves it.
    fn xray_node_kind(&self, node: &XrayNode) -> Option<&KindInfo> {
        match &node.group {
            Some(group) => {
                self.registry.kinds().iter().find(|k| k.kind == node.kind && k.group == *group)
            }
            None => self.registry.by_kind(&node.kind),
        }
    }

    /// Logs of the line's container, or of its pod.
    fn xray_logs(&mut self) -> Vec<Effect> {
        let Some(View::Xray(view)) = self.stack.last() else { return vec![] };
        // A workload's or a Service's line: all its pods.
        if view.opens() == Some(Opens::Pods)
            && let Some(node) = view.selected_node()
            && let Some(kind) = self.xray_node_kind(node)
        {
            let (kind, namespace) = (kind.qualified(), node.namespace.clone());
            let name = node.name.clone();
            return self.ask_workload_logs(ObjectRef { kind, namespace, name });
        }
        let Some((pod, container)) = view.pod_of() else { return vec![] };
        let containers = view.containers_of(pod);
        let (ns, name) = (pod.namespace.clone().unwrap_or_default(), pod.name.clone());
        // A tree that goes up from what a pod uses stops at the pod.
        if containers.is_empty() {
            return self.ask_containers_of(ns, name, crate::ContainerUse::Logs);
        }
        let container =
            container.or_else(|| (containers.len() == 1).then(|| containers[0].clone()));
        self.open_logs_of(ns, name, container, containers)
    }

    /// Describe, YAML or explain of the selected line's object.
    fn xray_text(&mut self, kind: TextKind) -> Vec<Effect> {
        let Some(View::Xray(view)) = self.stack.last() else { return vec![] };
        let Some(node) = view.selected_node() else { return vec![] };
        let Some(info) = self.xray_node_kind(node) else { return vec![] };
        let object = ObjectRef {
            kind: info.qualified(),
            namespace: if info.namespaced { node.namespace.clone() } else { None },
            name: node.name.clone(),
        };
        self.push_text(kind, object)
    }
}

/// The kinds Xray starts from.
pub(crate) fn xray_kind(plural: &str, group: &str) -> bool {
    match group {
        "" => matches!(
            plural,
            "pods"
                | "services"
                | "secrets"
                | "configmaps"
                | "persistentvolumeclaims"
                | "serviceaccounts"
        ),
        "apps" => matches!(plural, "deployments" | "statefulsets" | "daemonsets" | "replicasets"),
        "batch" => matches!(plural, "jobs" | "cronjobs"),
        ARGO => matches!(plural, "rollouts" | "applications"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::health::Health;

    fn node(depth: usize, kind: &str, name: &str, health: Health) -> XrayNode {
        XrayNode {
            depth,
            kind: kind.into(),
            name: name.into(),
            namespace: Some("shop".into()),
            info: String::new(),
            health,
            how: None,
            group: None,
            remote: None,
        }
    }

    fn view() -> XrayView {
        let mut v =
            XrayView::new(1, "deployments.apps".into(), Some("shop".into()), Some("web".into()));
        v.set_nodes(
            vec![
                node(0, "Deployment", "web", Health::Warn),
                node(1, "Service", "web", Health::Ok),
                node(1, "Pod", "web-1", Health::Error),
                node(2, "Container", "app", Health::Error),
                node(3, "Secret", "db", Health::Ok),
                node(2, "ServiceAccount", "default", Health::Ok),
                node(1, "Pod", "web-2", Health::Ok),
            ],
            10,
        );
        v
    }

    fn drawn(v: &XrayView) -> Vec<String> {
        v.shown().map(|(n, prefix)| format!("{prefix}{} {}", n.kind, n.name)).collect()
    }

    #[test]
    fn the_tree_has_its_lines() {
        assert_eq!(
            drawn(&view()),
            [
                "Deployment web",
                "├─ Service web",
                "├─ Pod web-1",
                "│  ├─ Container app",
                "│  │  └─ Secret db",
                "│  └─ ServiceAccount default",
                "└─ Pod web-2",
            ]
        );
    }

    #[test]
    fn filters_keep_what_matches_and_what_it_is_under() {
        let mut v = view();
        v.set_filter("db");
        assert_eq!(
            drawn(&v),
            ["Deployment web", "└─ Pod web-1", "   └─ Container app", "      └─ Secret db"]
        );
        v.set_filter("");
        v.faults = true;
        v.refresh();
        assert_eq!(drawn(&v), ["Deployment web", "└─ Pod web-1", "   └─ Container app"]);
    }

    #[test]
    fn a_new_tree_keeps_the_cursor_on_its_line_and_at_its_height() {
        let mut v = view();
        (v.selected, v.scroll) = (4, 3); // Secret db, second on the screen
        let mut nodes = v.nodes.clone();
        nodes.insert(1, node(1, "Service", "web-admin", Health::Ok));
        v.set_nodes(nodes.clone(), 3);
        assert_eq!((v.selected_node().unwrap().name.as_str(), v.scroll), ("db", 4));
        // Its pod is replaced: the cursor goes to the line above it.
        nodes.drain(3..7);
        v.set_nodes(nodes, 3);
        assert_eq!(v.selected_node().unwrap().kind, "Service");
        assert_eq!(v.scroll, 1, "no further than the last page");
    }

    #[test]
    fn a_new_tree_keeps_the_filter() {
        let mut v = view();
        v.set_filter("web-2");
        v.selected = 1;
        let mut nodes = v.nodes.clone();
        nodes.push(node(1, "Pod", "web-3", Health::Ok));
        v.set_nodes(nodes, 10);
        assert_eq!(drawn(&v), ["Deployment web", "└─ Pod web-2"]);
        assert_eq!(v.selected, 1);
    }

    #[test]
    fn logs_find_the_pod_and_container_of_a_line() {
        let mut v = view();
        v.selected = 4; // Secret db, under container app
        let (pod, container) = v.pod_of().unwrap();
        assert_eq!((pod.name.as_str(), container.as_deref()), ("web-1", Some("app")));
        v.selected = 2;
        let (pod, container) = v.pod_of().unwrap();
        assert_eq!((pod.name.as_str(), container), ("web-1", None));
        assert_eq!(v.containers_of(pod), ["app"]);
        v.selected = 1;
        assert!(v.pod_of().is_none(), "a Service has no pod");
    }
}
