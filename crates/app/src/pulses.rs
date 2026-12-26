//! Pulses: the cluster at a glance. One live table per kind, shown as a
//! tile of counts by health, and the last hour's warning events below.

use model::feed::Scope;
use model::kinds::KindInfo;
use model::table::Table;

use crate::keys::{Code, Key};
use crate::{App, Effect, Source, TableView, TextKind, View, layout};

/// The kinds with a tile, and their labels, in order.
pub const PULSE_KINDS: [(&str, &str); 7] = [
    ("pods", "Pods"),
    ("deployments", "Deployments"),
    ("statefulsets", "StatefulSets"),
    ("daemonsets", "DaemonSets"),
    ("jobs", "Jobs"),
    ("persistentvolumeclaims", "PVCs"),
    ("nodes", "Nodes"),
];

/// Warnings older than this are left out.
const WARNING_WINDOW_SECS: f64 = 3600.0;

#[derive(Debug, Clone)]
pub struct PulsesView {
    /// `None` for all namespaces.
    pub namespace: Option<String>,
    /// One per kind the cluster has, in `PULSE_KINDS` order.
    pub tiles: Vec<Tile>,
    pub warnings: TableView,
}

#[derive(Debug, Clone)]
pub struct Tile {
    pub label: &'static str,
    pub view: TableView,
}

impl PulsesView {
    pub(crate) fn tables_mut(&mut self) -> impl Iterator<Item = &mut TableView> {
        self.tiles.iter_mut().map(|t| &mut t.view).chain(std::iter::once(&mut self.warnings))
    }

    pub(crate) fn watch_ids(&self) -> Vec<crate::Id> {
        self.tiles
            .iter()
            .map(|t| &t.view)
            .chain(std::iter::once(&self.warnings))
            .filter_map(|t| t.watch_id())
            .collect()
    }
}

impl App {
    /// `:pulses`: watches the tile kinds and the warnings.
    pub(crate) fn open_pulses(&mut self) -> Vec<Effect> {
        let mut effects = self.clear_stack();
        let namespace = self.namespace.clone();
        let mut tiles = Vec::new();
        for (name, label) in PULSE_KINDS {
            let Some(kind) = self.registry.kinds().iter().find(|k| k.group_matches(name)).cloned()
            else {
                continue;
            };
            let scope = Scope {
                namespace: if kind.namespaced { namespace.clone() } else { None },
                ..Scope::default()
            };
            let (view, effect) = self.watched(kind, scope);
            effects.push(effect);
            tiles.push(Tile { label, view });
        }
        let Some(events) = self.registry.resolve("events").cloned() else {
            self.flash_error("this cluster has no events".into());
            return effects;
        };
        let scope = Scope { namespace, labels: None, fields: Some("type=Warning".into()) };
        let (warnings, effect) = self.watched(events, scope);
        effects.push(effect);
        self.stack.push(View::Pulses(PulsesView {
            namespace: self.namespace.clone(),
            tiles,
            warnings,
        }));
        self.resize_viewports();
        effects
    }

    fn watched(&mut self, kind: KindInfo, scope: Scope) -> (TableView, Effect) {
        let id = self.next_id();
        let source =
            Source::Kind { kind: kind.clone(), scope: scope.clone(), about: None, watch: id };
        let view = TableView {
            source,
            table: Table::default(),
            stale: None,
            stale_since: None,
            extras: Vec::new(),
            aux_watch: None,
            loading: true,
        };
        (view, Effect::Watch { id, kind, scope })
    }

    pub(crate) fn pulses_key(&mut self, key: Key) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.stack.last_mut() else { return vec![] };
        let t = &mut p.warnings.table;
        match (key.code, key.ctrl) {
            (Code::Up, _) | (Code::Char('k'), false) => t.move_by(-1),
            (Code::Down, _) | (Code::Char('j'), false) => t.move_by(1),
            (Code::PageUp, _) | (Code::Char('b'), true) => t.page(-1),
            (Code::PageDown, _) | (Code::Char('f'), true) => t.page(1),
            (Code::Home, _) => t.top(),
            (Code::End, _) => t.bottom(),
            (Code::Char(c @ '0'..='9'), false) => {
                let ns = match c.to_digit(10).unwrap_or(0) as usize {
                    0 => None,
                    n => match self.favourites.get(n - 1) {
                        Some(ns) => Some(ns.clone()),
                        None => return vec![],
                    },
                };
                if let Some(ns) = &ns {
                    self.remember(ns);
                }
                self.namespace = ns;
                return self.open_pulses();
            }
            (Code::Char('d'), false) => return self.open_warning(TextKind::Describe),
            (Code::Char('y'), false) => return self.open_warning(TextKind::Yaml),
            (Code::Esc, _) => return self.pop(),
            _ => {}
        }
        vec![]
    }

    /// Describe or YAML of the selected warning event.
    fn open_warning(&mut self, kind: TextKind) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.stack.last() else { return vec![] };
        let Some(row) = p.warnings.table.selected() else { return vec![] };
        let object = model::feed::ObjectRef {
            kind: "events".into(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        self.push_text(kind, object)
    }

    /// Rows for the warnings table on screen.
    pub(crate) fn pulse_viewports(&mut self) {
        let (width, height, chrome) = (self.width, self.height, self.chrome());
        for view in &mut self.stack {
            if let View::Pulses(p) = view {
                let rows = layout::pulse_warning_rows(width, height, chrome, p.tiles.len());
                p.warnings.table.set_viewport(rows);
            }
        }
    }

    /// Warnings are kept to the last hour once their columns are known.
    pub(crate) fn pulse_columns_known(view: &mut TableView) {
        view.table.set_recent("LAST SEEN", WARNING_WINDOW_SECS);
    }
}
