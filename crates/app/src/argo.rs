//! Argo CD Applications: the resources an app manages, opened from it.

use model::feed::{AppResource, AppResources, ObjectRef};
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::{App, ContainerUse, Effect, Id, Source, TableView, TextKind, View};

impl App {
    /// `enter` on an app in the Applications table.
    pub(crate) fn open_app_resources_row(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        let app = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        self.open_app_resources(app)
    }

    pub(crate) fn open_app_resources(&mut self, app: ObjectRef) -> Vec<Effect> {
        let id = self.next_id();
        let columns = ["KIND", "NAMESPACE", "NAME", "SYNC", "HEALTH", "MESSAGE"];
        self.stack.push(View::Table(TableView {
            source: Source::AppResources {
                app: app.clone(),
                id,
                resources: AppResources { resources: vec![], remote: None },
            },
            table: Table::new(columns.map(String::from).to_vec()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
        vec![Effect::AppResources { id, app }]
    }

    /// Every few seconds, the resources on top again.
    pub(crate) fn refresh_app_resources(&self) -> Option<Effect> {
        match self.stack.last() {
            Some(View::Table(TableView {
                source: Source::AppResources { app, id, .. }, ..
            })) => Some(Effect::AppResources { id: *id, app: app.clone() }),
            _ => None,
        }
    }

    pub(crate) fn app_resources_event(&mut self, id: Id, result: Result<AppResources, String>) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(&t.source, Source::AppResources { id: i, .. } if *i == id) => Some(t),
            _ => None,
        }) else {
            return;
        };
        view.loading = false;
        let fresh = match result {
            Ok(fresh) => fresh,
            Err(e) => {
                view.stale = Some(e);
                return;
            }
        };
        view.stale = None;
        let rows: Vec<Row> = fresh
            .resources
            .iter()
            .map(|r| {
                let uid = format!(
                    "{}/{}/{}/{}",
                    r.group,
                    r.kind,
                    r.namespace.as_deref().unwrap_or(""),
                    r.name
                );
                let cells = vec![
                    r.kind.clone(),
                    r.namespace.clone().unwrap_or_else(|| "-".into()),
                    r.name.clone(),
                    r.sync.clone(),
                    r.health.clone(),
                    r.message.clone(),
                ];
                Row::new(uid, r.namespace.clone(), r.name.clone(), cells)
            })
            .collect();
        // Keep the cursor's row across reads.
        let selected = view.table.selected().map(|r| r.uid.clone());
        view.table.clear();
        view.table.apply(rows, &[]);
        if let Some(uid) = selected {
            view.table.select(&uid);
        }
        if let Source::AppResources { resources, .. } = &mut view.source {
            *resources = fresh;
        }
    }

    /// The selected resource, its kind, and why it can't be opened.
    fn selected_resource(&self) -> Result<(AppResource, KindInfo), String> {
        let Some(View::Table(view)) = self.stack.last() else { return Err(String::new()) };
        let Source::AppResources { resources, .. } = &view.source else {
            return Err(String::new());
        };
        let Some(row) = view.table.selected() else { return Err(String::new()) };
        let r = resources
            .resources
            .iter()
            .find(|r| {
                r.name == row.name
                    && r.namespace == row.namespace
                    && row.cells.first() == Some(&r.kind)
            })
            .cloned()
            .ok_or_else(String::new)?;
        let path = match &r.namespace {
            Some(ns) => format!("{} {ns}/{}", r.kind, r.name),
            None => format!("{} {}", r.kind, r.name),
        };
        if let Some(cluster) = &resources.remote {
            return Err(format!("{path} is in cluster {cluster}: not opened here"));
        }
        if r.health == "Missing" {
            return Err(format!("{path} doesn't exist yet"));
        }
        let kind = self
            .registry
            .kinds()
            .iter()
            .find(|k| k.kind == r.kind && k.group == r.group)
            .cloned()
            .ok_or_else(|| format!("this cluster doesn't serve {}", r.kind))?;
        Ok((r, kind))
    }

    /// `enter` on a resource: a child app's resources, else the object's own
    /// table, filtered to it.
    pub(crate) fn open_app_resource(&mut self) -> Vec<Effect> {
        let (r, kind) = match self.selected_resource() {
            Ok(found) => found,
            Err(why) => {
                if !why.is_empty() {
                    self.flash_warn(why);
                }
                return vec![];
            }
        };
        if kind.group == "argoproj.io" && kind.plural == "applications" {
            let app = ObjectRef { kind: kind.qualified(), namespace: r.namespace, name: r.name };
            return self.open_app_resources(app);
        }
        let ns = r.namespace.unwrap_or_else(|| "all".into());
        let name: String = r
            .name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' { c.to_string() } else { format!("\\{c}") })
            .collect();
        self.command(&format!("{} {ns} /^{name}$", kind.qualified()))
    }

    /// `d`, `y`, `X`, `l` and `r` on an app's resources.
    pub(crate) fn app_resource_key(&mut self, key: char) -> Vec<Effect> {
        if key == 'r' {
            return self.refresh_app_resources().into_iter().collect();
        }
        let (r, kind) = match self.selected_resource() {
            Ok(found) => found,
            Err(why) => {
                if !why.is_empty() {
                    self.flash_warn(why);
                }
                return vec![];
            }
        };
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: if kind.namespaced { r.namespace.clone() } else { None },
            name: r.name.clone(),
        };
        match key {
            'd' => self.push_text(TextKind::Describe, object),
            'y' => self.push_text(TextKind::Yaml, object),
            'X' => self.push_text(TextKind::Explain, object),
            'l' if kind.plural == "pods" && kind.group.is_empty() => {
                self.ask_containers_of(r.namespace.unwrap_or_default(), r.name, ContainerUse::Logs)
            }
            'l' => {
                self.flash_warn("logs are a pod's: enter opens this one's table".into());
                vec![]
            }
            _ => vec![],
        }
    }
}
