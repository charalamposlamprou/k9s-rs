//! Pulses: the cluster at a glance. One live table per kind, shown as a
//! tile of counts by health, and the last hour's warning events below.

use model::feed::Scope;
use model::health::Health;
use model::kinds::KindInfo;
use model::table::Table;

use crate::keys::{Code, Key};
use crate::{App, Effect, Source, TableView, TextKind, View, layout};

/// The kinds with a tile, and their labels, in order.
pub const PULSE_KINDS: [(&str, &str); 8] = [
    ("nodes", "Nodes"),
    ("pods", "Pods"),
    ("deployments", "Deployments"),
    ("statefulsets", "StatefulSets"),
    ("daemonsets", "DaemonSets"),
    ("jobs", "Jobs"),
    ("cronjobs", "CronJobs"),
    ("persistentvolumeclaims", "PVCs"),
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
    /// The tile with the cursor, or `None` for the warnings.
    pub focus: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Tile {
    pub label: &'static str,
    pub view: TableView,
    /// The kind's own breakdown, problems first: `pending 1`, `↻2/1h`.
    pub breakdown: Vec<(String, Health)>,
}

/// What the headline counts, from the tiles' cached counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headline {
    pub failing: usize,
    pub progressing: usize,
    pub nodes_not_ready: usize,
    /// Tiles still waiting for their first list.
    pub loading: Vec<&'static str>,
}

impl PulsesView {
    /// Failing and progressing objects (nodes apart), nodes not ready, and
    /// what is still loading. A cordoned node is a choice, not a fault.
    pub fn headline(&self) -> Headline {
        let mut h = Headline::default();
        for t in &self.tiles {
            if t.view.loading {
                h.loading.push(t.label);
                continue;
            }
            if t.view.forbidden() {
                continue;
            }
            if t.label == "Nodes" {
                h.nodes_not_ready = count_of(&t.breakdown, "not ready");
                continue;
            }
            let [_, warn, error, _] = t.view.table.health_counts();
            h.failing += error;
            h.progressing += warn;
        }
        h
    }
}

fn count_of(breakdown: &[(String, Health)], what: &str) -> usize {
    breakdown.iter().find_map(|(text, _)| text.strip_prefix(what)?.trim().parse().ok()).unwrap_or(0)
}

/// A tile's breakdown from its table's rows: the parts that matter for
/// its kind, problems first, zeros left out.
pub fn breakdown(label: &str, table: &Table) -> Vec<(String, Health)> {
    let col = |name: &str| table.columns().iter().position(|c| c.eq_ignore_ascii_case(name));
    let cells = |i: Option<usize>| -> Vec<&str> {
        let Some(i) = i else { return vec![] };
        table.rows().filter_map(|r| r.cells.get(i).map(String::as_str)).collect()
    };
    let count = |values: &[&str], f: &dyn Fn(&str) -> bool| values.iter().filter(|v| f(v)).count();
    let mut out: Vec<(String, Health)> = Vec::new();
    let mut push = |text: String, n: usize, health: Health| {
        if n > 0 {
            out.push((text, health));
        }
    };
    match label {
        "Nodes" => {
            let status = cells(col("STATUS"));
            let not_ready = count(&status, &|s| !s.split(',').any(|w| w == "Ready"));
            let cordoned = count(&status, &|s| s.contains("SchedulingDisabled"));
            push(format!("not ready {not_ready}"), not_ready, Health::Error);
            push(format!("cordoned {cordoned}"), cordoned, Health::Warn);
        }
        "Pods" => {
            let status = cells(col("STATUS"));
            let pending = count(&status, &|s| s == "Pending");
            let restarted = count(&cells(col("RESTARTS")), &|r| {
                r.split_once('(')
                    .and_then(|(_, rest)| rest.strip_suffix(" ago)"))
                    .and_then(|age| model::table::age_seconds(age.trim()))
                    .is_some_and(|age| age <= 3600.0)
            });
            let running = count(&status, &|s| s == "Running");
            push(format!("pending {pending}"), pending, Health::Warn);
            push(format!("↻{restarted}/1h"), restarted, Health::Warn);
            push(format!("running {running}"), running, Health::Ok);
        }
        "CronJobs" => {
            let suspended = count(&cells(col("SUSPEND")), &|s| s == "True");
            let active = count(&cells(col("ACTIVE")), &|a| a.parse::<u64>().is_ok_and(|n| n > 0));
            push(format!("suspended {suspended}"), suspended, Health::Warn);
            push(format!("active {active}"), active, Health::Ok);
        }
        "PVCs" => {
            let status = cells(col("STATUS"));
            let pending = count(&status, &|s| s == "Pending");
            let lost = count(&status, &|s| s == "Lost");
            let bound = count(&status, &|s| s == "Bound");
            push(format!("pending {pending}"), pending, Health::Warn);
            push(format!("lost {lost}"), lost, Health::Error);
            push(format!("bound {bound}"), bound, Health::Ok);
        }
        _ => {}
    }
    out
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
            tiles.push(Tile { label, view, breakdown: vec![] });
        }
        let Some(events) = self.registry.resolve("events").cloned() else {
            self.flash_error("this cluster has no events".into());
            return effects;
        };
        let scope = Scope { namespace, labels: None, fields: Some("type=Warning".into()) };
        let (warnings, effect) = self.watched(events, scope);
        effects.push(effect);
        let focus = (!tiles.is_empty()).then_some(0);
        self.stack.push(View::Pulses(PulsesView {
            namespace: self.namespace.clone(),
            tiles,
            warnings,
            focus,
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
        let columns = layout::pulse_columns(self.width);
        let Some(View::Pulses(p)) = self.stack.last_mut() else { return vec![] };
        let tiles = p.tiles.len();
        let at_top = p.warnings.table.cursor() == 0;
        let t = &mut p.warnings.table;
        match (key.code, key.ctrl, p.focus) {
            (Code::Left, _, Some(i)) | (Code::Char('h'), false, Some(i)) => {
                p.focus = Some(i.saturating_sub(1))
            }
            (Code::Right, _, Some(i)) | (Code::Char('l'), false, Some(i)) => {
                p.focus = Some((i + 1).min(tiles.saturating_sub(1)))
            }
            (Code::Up, _, Some(i)) | (Code::Char('k'), false, Some(i)) => {
                p.focus = Some(i.saturating_sub(columns).min(i))
            }
            (Code::Down, _, Some(i)) | (Code::Char('j'), false, Some(i)) => {
                p.focus = if i + columns < tiles { Some(i + columns) } else { None };
            }
            (Code::Up, _, None) | (Code::Char('k'), false, None) if at_top && tiles > 0 => {
                p.focus = Some(tiles - 1);
            }
            (Code::Enter, _, Some(i)) => return self.open_tile(i),
            (Code::Enter, _, None) => return self.open_warning_object(),
            (Code::Char('r'), false, _) => return self.open_pulses(),
            (Code::Up, _, None) | (Code::Char('k'), false, None) => t.move_by(-1),
            (Code::Down, _, None) | (Code::Char('j'), false, None) => t.move_by(1),
            (Code::PageUp, _, _) | (Code::Char('b'), true, _) => t.page(-1),
            (Code::PageDown, _, _) | (Code::Char('f'), true, _) => t.page(1),
            (Code::Home, _, _) => t.top(),
            (Code::End, _, _) => t.bottom(),
            (Code::Char(c @ '0'..='9'), false, _) => {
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
            (Code::Char('d'), false, _) => return self.open_warning(TextKind::Describe),
            (Code::Char('y'), false, _) => return self.open_warning(TextKind::Yaml),
            (Code::Esc, _, _) => return self.pop(),
            _ => {}
        }
        vec![]
    }

    /// `enter` on a tile: the kind's table in the same scope, faults only
    /// when the tile has failing or progressing rows.
    fn open_tile(&mut self, index: usize) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.stack.last() else { return vec![] };
        let Some(tile) = p.tiles.get(index) else { return vec![] };
        let Some(kind) = tile.view.kind() else { return vec![] };
        let [_, warn, error, _] = tile.view.table.health_counts();
        let scope = if kind.namespaced {
            p.namespace.clone().unwrap_or_else(|| "all".into())
        } else {
            String::new()
        };
        let command = format!("{} {scope}", kind.qualified());
        let effects = self.command(command.trim());
        if warn + error > 0
            && let Some(View::Table(t)) = self.stack.last_mut()
        {
            t.table.set_faults_only(true);
        }
        effects
    }

    /// `enter` on a warning: its object's table, filtered to it.
    fn open_warning_object(&mut self) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.stack.last() else { return vec![] };
        let Some(row) = p.warnings.table.selected() else { return vec![] };
        let column = p.warnings.table.columns().iter().position(|c| c == "OBJECT");
        let Some(object) = column.and_then(|i| row.cells.get(i)) else { return vec![] };
        let Some((kind, name)) = object.split_once('/') else { return vec![] };
        if self.registry.resolve(kind).is_none() {
            self.flash_warn(format!("no table for {kind}"));
            return vec![];
        }
        let ns = row.namespace.clone().unwrap_or_else(|| "all".into());
        self.command(&format!("{kind} {ns} /^{}$", regex_escape(name)))
    }

    /// The tile whose watch is `id` reads its breakdown again.
    pub(crate) fn pulse_breakdown(&mut self, id: crate::Id) {
        for view in &mut self.stack {
            if let View::Pulses(p) = view
                && let Some(tile) = p.tiles.iter_mut().find(|t| t.view.watch_id() == Some(id))
            {
                tile.breakdown = breakdown(tile.label, &tile.view.table);
            }
        }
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

fn regex_escape(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c.to_string() } else { format!("\\{c}") })
        .collect()
}
