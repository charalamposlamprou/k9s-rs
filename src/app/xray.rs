//! The Xray view's keys, and opening it: `x` on a table row, `:xray`.

use std::collections::BTreeSet;

use super::command::NsArg;
use super::keymap::Action;
use super::prompt::Prompt;
use super::{App, Effect, LogTarget, ManagedAction, ObjectRef, TableMode, TextKind, View, ViewId, XrayView};
use crate::model::xray::{NodeKind, needs};
use crate::xray_gather::{Gathered, XrayKinds, XrayRequest, XrayRoot};

/// The kinds Xray draws a tree from: workloads, pods, Services, Argo CD
/// Applications, and what pods use.
fn supported(kind: &crate::model::registry::ResourceKind) -> bool {
    !needs(kind).is_empty()
}

impl App {
    /// `x` on a resource table's row of a kind Xray knows, or on a
    /// resource among an Argo CD app's (here, of such a kind); elsewhere
    /// nothing.
    pub(super) fn open_xray_selected(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let target = match &t.mode {
            TableMode::Resource if supported(&t.kind) => {
                let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
                ObjectRef { kind: t.kind.clone(), namespace, name: row.name.clone() }
            }
            // In another cluster, missing or of an unknown kind: it says why.
            TableMode::AppResources { .. } => match self.managed_target() {
                Some((target, _)) if supported(&target.kind) => target,
                Some((target, _)) => {
                    self.flash_info(format!("xray doesn't draw {}", target.kind.plural));
                    return Vec::new();
                }
                None => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        self.open_xray(XrayRoot::Object(target))
    }

    /// `:xray <kind> [<ns>|all]`: one tree per object of the kind, in the
    /// namespace given, else the current one.
    pub(super) fn xray_command(&mut self, kind: &str, namespace: Option<NsArg>) -> Vec<Effect> {
        let Some(kind) = self.registry.lookup(kind).cloned() else {
            self.flash_error(format!("unknown resource {kind:?}"));
            return Vec::new();
        };
        if !supported(&kind) {
            self.flash_error(format!(
                "xray shows workloads, pods, services, apps and what pods use, not {}",
                kind.plural
            ));
            return Vec::new();
        }
        let namespace = match namespace {
            Some(NsArg::All) => None,
            Some(NsArg::Named(ns)) => Some(ns),
            None => self.namespace.clone(),
        };
        self.open_xray(XrayRoot::Forest { kind, namespace })
    }

    fn open_xray(&mut self, root: XrayRoot) -> Vec<Effect> {
        let id = self.next_id();
        self.views.push(View::Xray(XrayView::new(id, root)));
        self.xray_fetch(id, Vec::new(), false).into_iter().collect()
    }

    /// The fetch of the view `view`: all of it again, or (`merge`) the
    /// child apps `apps` opened, skipping what's fetched.
    fn xray_fetch(&mut self, view: ViewId, apps: Vec<ObjectRef>, merge: bool) -> Option<Effect> {
        let kinds = XrayKinds::from_registry(&self.registry);
        let Some(View::Xray(x)) = self.views.iter_mut().find(|v| v.id() == view) else { return None };
        x.loading = true;
        let (apps, skip) = if merge { (apps, x.fetched.clone()) } else { (x.apps.clone(), BTreeSet::new()) };
        let request = XrayRequest { root: x.root.clone(), apps, skip, kinds };
        self.dirty = true;
        Some(Effect::Xray { view, request: Box::new(request), merge })
    }

    /// A fetch arrived: the trees are built again (or show the error).
    pub(super) fn xrayed(&mut self, view: ViewId, merge: bool, result: Result<Box<Gathered>, String>) {
        let Some(View::Xray(x)) = self.views.iter_mut().find(|v| v.id() == view) else { return };
        match result {
            Ok(g) => x.gathered(*g, merge),
            // A child app that couldn't be fetched leaves the trees be.
            Err(e) if merge => {
                x.loading = false;
                self.flash_error(e);
            }
            Err(e) => x.failed(e),
        }
        self.dirty = true;
    }

    pub(super) fn xray_action(&mut self, action: Action) -> Vec<Effect> {
        let Some(View::Xray(x)) = self.views.last_mut() else { return Vec::new() };
        let page = x.page();
        match action {
            Action::Back if !x.filter.is_empty() => x.set_filter(""),
            Action::Back if x.faults => x.set_faults(false),
            Action::Back => return self.back(),
            Action::Up => x.move_by(-1),
            Action::Down => x.move_by(1),
            Action::PageUp => x.move_by(-page),
            Action::PageDown => x.move_by(page),
            Action::Top => x.selected = 0,
            Action::Bottom => x.move_by(isize::MAX / 2),
            Action::Filter => {
                let current = x.filter.clone();
                self.prompt = Some(Prompt::filter(&current));
            }
            Action::Faults => {
                let on = !x.faults;
                x.set_faults(on);
            }
            Action::Fold => {
                if let Some(app) = x.toggle() {
                    x.apps.push(app.clone());
                    let id = x.id;
                    // One fetch per view: a new one stops the running one, so
                    // while one runs, everything (every opened app) again.
                    let merge = !x.loading;
                    let apps = if merge { vec![app] } else { Vec::new() };
                    return self.xray_fetch(id, apps, merge).into_iter().collect();
                }
            }
            Action::Refresh => {
                let id = x.id;
                return self.xray_fetch(id, Vec::new(), false).into_iter().collect();
            }
            Action::Enter | Action::Explain | Action::Describe | Action::Yaml | Action::Logs => {
                return self.xray_open(action);
            }
            _ => {}
        }
        Vec::new()
    }

    /// `enter`, `X`, `d`, `y` or `l` on the selected node: on an object as
    /// in its own table, on a container its logs (else its pod).
    fn xray_open(&mut self, action: Action) -> Vec<Effect> {
        let Some(View::Xray(x)) = self.views.last() else { return Vec::new() };
        let view = x.id;
        let Some((node, path)) = x.selected_node() else { return Vec::new() };
        let (target, container) = match &node.kind {
            NodeKind::Object(r) if !x.under_remote_app(path) => (r.clone(), None),
            NodeKind::Container { pod, name, .. } => (pod.clone(), Some(name.clone())),
            _ => {
                self.flash_info("nothing to open here");
                return Vec::new();
            }
        };
        let target = self.served(target);
        if let Some(container) = container
            && matches!(action, Action::Enter | Action::Logs)
        {
            let namespace = target.namespace.clone().unwrap_or_default();
            return self.open_logs(LogTarget { namespace, pod: target.name, container: Some(container) }, false);
        }
        match action {
            Action::Enter if target.kind.is("argoproj.io", "applications") => self.open_app_resources(target),
            Action::Enter => vec![Effect::FetchManaged { view, target: Box::new(target), then: ManagedAction::Enter }],
            Action::Logs if target.kind.is("", "pods") => {
                vec![Effect::FetchManaged { view, target: Box::new(target), then: ManagedAction::Logs }]
            }
            Action::Logs => {
                self.flash_info("logs are for pods and containers");
                Vec::new()
            }
            Action::Explain => self.push_explain(target),
            Action::Describe => self.push_text(target, TextKind::Describe),
            _ => self.push_text(target, TextKind::Yaml { reveal: false }),
        }
    }

    /// `r` with the kind as the cluster serves it, when it does.
    fn served(&self, mut r: ObjectRef) -> ObjectRef {
        if let Some(kind) = self.registry.lookup_kind(&r.kind.group, &r.kind.kind) {
            let namespaced = r.namespace.is_some();
            r.kind = kind.clone();
            if !namespaced {
                r.namespace = None;
            }
        }
        r
    }
}
