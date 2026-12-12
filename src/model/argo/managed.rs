//! Whether Argo CD manages an object, and what a change to it leads to.
//! An object's tracking annotation or label names an app; only when that
//! app lists the object among its `status.resources` does it manage it
//! (Helm sets the same label, so the label alone says nothing).

use kube::core::DynamicObject;
use serde_json::Value;

use super::remote_cluster;
use crate::config::GuardAction;
use crate::model::registry::{ObjectRef, ResourceKind};

/// Argo CD's default tracking label; Helm sets it too.
pub const TRACKING_LABEL: &str = "app.kubernetes.io/instance";
/// Argo CD's tracking annotation: `<app>:<group>/<Kind>:<namespace>/<name>`.
pub const TRACKING_ANNOTATION: &str = "argocd.argoproj.io/tracking-id";

/// The Argo CD Application that manages an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    pub app: ObjectRef,
    /// Auto-sync with self-heal: a change made by hand is undone.
    pub self_heal: bool,
}

/// The app an object's tracking annotation names, else its tracking label,
/// as written: `<name>`, or `<namespace>_<name>` for an app outside Argo
/// CD's own namespace.
pub fn tracked_app_name(obj: &DynamicObject) -> Option<String> {
    let annotation = obj.metadata.annotations.as_ref().and_then(|a| a.get(TRACKING_ANNOTATION));
    let from_annotation = annotation.and_then(|a| a.split_once(':')).map(|(app, _)| app);
    let label = obj.metadata.labels.as_ref().and_then(|l| l.get(TRACKING_LABEL)).map(String::as_str);
    from_annotation.or(label).filter(|a| !a.is_empty()).map(str::to_owned)
}

/// A tracked app name's namespace, when it says one, and the app's name.
/// Neither a namespace nor an app's name can have an `_`.
pub fn split_tracked(tracked: &str) -> (Option<&str>, &str) {
    match tracked.split_once('_') {
        Some((ns, name)) => (Some(ns), name),
        None => (None, tracked),
    }
}

/// The app among `apps` that manages `obj` (of `kind`), if any.
pub fn managed_by(obj: &DynamicObject, kind: &ResourceKind, apps: &[DynamicObject]) -> Option<Managed> {
    let tracked = tracked_app_name(obj)?;
    let name = obj.metadata.name.as_deref()?;
    let namespace = obj.metadata.namespace.as_deref().filter(|_| kind.namespaced);
    managing_app(&tracked, kind, namespace, name, apps)
}

/// [`managed_by`] for the object `name` in `namespace` (`None`: cluster
/// scope) whose tracking names `tracked`: an app of that name (in the
/// namespace it names, if it names one) on this cluster that lists the
/// object among its `status.resources`. A pod never is: Argo CD manages
/// what makes it.
pub fn managing_app(
    tracked: &str,
    kind: &ResourceKind,
    namespace: Option<&str>,
    name: &str,
    apps: &[DynamicObject],
) -> Option<Managed> {
    if kind.is("", "pods") {
        return None;
    }
    let (app_ns, app_name) = split_tracked(tracked);
    let lists = |app: &DynamicObject| {
        let resources = app.data.pointer("/status/resources").and_then(Value::as_array);
        resources.into_iter().flatten().any(|r| {
            let text = |k: &str| r[k].as_str().unwrap_or_default();
            text("group") == kind.group
                && text("kind") == kind.kind
                && text("name") == name
                && text("namespace") == namespace.unwrap_or_default()
        })
    };
    let app = apps.iter().find(|app| {
        app.metadata.name.as_deref() == Some(app_name)
            && app_ns.is_none_or(|ns| app.metadata.namespace.as_deref() == Some(ns))
            && remote_cluster(app).is_none()
            && lists(app)
    })?;
    Some(Managed {
        app: ObjectRef {
            kind: applications_kind(app),
            namespace: app.metadata.namespace.clone(),
            name: app_name.to_owned(),
        },
        self_heal: self_heal(app),
    })
}

/// Auto-sync is on (Argo CD 3 can keep its settings with `enabled: false`)
/// with self-heal.
fn self_heal(app: &DynamicObject) -> bool {
    let Some(auto) = app.data.pointer("/spec/syncPolicy/automated").filter(|a| !a.is_null()) else { return false };
    auto["enabled"] != false && auto["selfHeal"] == true
}

/// Argo CD's Application kind, at the version `app` is served at.
fn applications_kind(app: &DynamicObject) -> ResourceKind {
    let version = app.types.as_ref().and_then(|t| t.api_version.split_once('/')).map_or("v1alpha1", |(_, v)| v);
    ResourceKind {
        group: "argoproj.io".into(),
        version: version.into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec!["app".into(), "apps".into()],
        namespaced: true,
        verbs: ["get", "list", "watch"].map(String::from).into(),
    }
}

/// The line a change dialog adds for `action` on an object `m` manages.
pub fn dialog_line(m: &Managed, action: GuardAction) -> String {
    match (m.self_heal, action) {
        (true, GuardAction::Delete | GuardAction::Kill) => "Argo CD will recreate it.".into(),
        (true, _) => "Argo CD (self-heal) will undo this.".into(),
        (false, _) => format!("This makes Argo CD app {} OutOfSync.", m.app.name),
    }
}

/// What explain says of an object `m` manages.
pub fn explain_line(m: &Managed) -> String {
    let x = &m.app.name;
    if m.self_heal {
        format!("managed by Argo CD app {x} (self-heal on): changes made here are undone within seconds")
    } else {
        format!("managed by Argo CD app {x} (self-heal off): changes here make {x} OutOfSync until the next sync")
    }
}

#[cfg(test)]
mod tests;
