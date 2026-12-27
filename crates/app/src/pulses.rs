//! Pulses: the cluster at a glance. One live table per kind, shown as a
//! tile of counts by health, and the last hour's warning events below, the
//! same reason on the same object as one line.

use std::collections::HashMap;

use model::feed::{Scope, WatchEvent};
use model::health::Health;
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::keys::{Code, Key};
use crate::{App, Effect, Source, TableView, TextKind, View, layout};

const APPS: &str = "Argo CD apps";

/// The kinds with a tile where the cluster serves them, and their labels,
/// in order.
pub const PULSE_KINDS: [(&str, &str); 10] = [
    ("nodes", "Nodes"),
    ("pods", "Pods"),
    ("deployments", "Deployments"),
    ("statefulsets", "StatefulSets"),
    ("daemonsets", "DaemonSets"),
    ("jobs", "Jobs"),
    ("cronjobs", "CronJobs"),
    ("persistentvolumeclaims", "PVCs"),
    ("applications.argoproj.io", APPS),
    ("rollouts.argoproj.io", "Rollouts"),
];

/// Warnings older than this are left out.
const WARNING_WINDOW_SECS: f64 = 3600.0;
/// Ticks between dropping the warnings that got too old.
const REFOLD_TICKS: u64 = 10;
/// What an object's name is cut to, so that the message shows too.
const OBJECT_WIDTH: usize = 32;

#[derive(Debug, Clone)]
pub struct PulsesView {
    /// `None` for all namespaces.
    pub namespace: Option<String>,
    /// One per kind the cluster has, in `PULSE_KINDS` order.
    pub tiles: Vec<Tile>,
    /// The warnings as shown, folded from `events`.
    pub warnings: TableView,
    /// The warning events themselves, by uid, and their columns.
    events: HashMap<String, Row>,
    event_columns: Vec<String>,
    /// The tile with the cursor, or `None` for the warnings.
    pub focus: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Tile {
    pub label: &'static str,
    pub view: TableView,
    /// The kind's own breakdown, problems first: `pending 1`, `↻2/1h`.
    pub breakdown: Vec<(String, Health)>,
    /// Counts only the Argo CD apps that deploy into this namespace,
    /// wherever they live (usually `argocd`).
    pub deploys_to: Option<String>,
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
            if t.view.forbidden() {
                continue;
            }
            if t.view.loading {
                h.loading.push(t.label);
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
        APPS => {
            let health = cells(col("HEALTH"));
            let sync = cells(col("SYNC"));
            for (what, h) in [("Degraded", Health::Error), ("Missing", Health::Error)] {
                let n = count(&health, &|s| s == what);
                push(format!("{} {n}", what.to_lowercase()), n, h);
            }
            let failed = count(&cells(col("LAST SYNC")), &|s| matches!(s, "Failed" | "Error"));
            let out_of_sync = count(&sync, &|s| s == "OutOfSync");
            let synced = count(&sync, &|s| s == "Synced");
            push(format!("sync failed {failed}"), failed, Health::Error);
            push(format!("out of sync {out_of_sync}"), out_of_sync, Health::Warn);
            push(format!("synced {synced}"), synced, Health::Ok);
        }
        "Rollouts" => {
            let status = cells(col("STATUS"));
            for (what, h) in [("Degraded", Health::Error), ("Paused", Health::Warn)] {
                let n = count(&status, &|s| s == what);
                push(format!("{} {n}", what.to_lowercase()), n, h);
            }
        }
        _ => {}
    }
    out
}

/// One line per namespace, reason and object among the last hour's
/// warnings: the newest event's message, age and count (Kubernetes counts
/// the repeats of an event itself, so a sum would count them twice).
fn fold(columns: &[String], events: &HashMap<String, Row>, now: i64, all: bool) -> Vec<Row> {
    let at = |name: &str| columns.iter().position(|c| c == name);
    let (Some(seen), Some(reason), Some(object), Some(message)) =
        (at("LAST SEEN"), at("REASON"), at("OBJECT"), at("MESSAGE"))
    else {
        return vec![];
    };
    let mut newest: HashMap<(Option<&str>, &str, &str), (f64, &Row)> = HashMap::new();
    for e in events.values() {
        let Some(age) = e.age(now, seen).filter(|a| *a <= WARNING_WINDOW_SECS) else { continue };
        let (Some(r), Some(o)) = (e.cells.get(reason), e.cells.get(object)) else { continue };
        let kept = newest.entry((e.namespace.as_deref(), r, o)).or_insert((age, e));
        if (age, &e.uid) < (kept.0, &kept.1.uid) {
            *kept = (age, e);
        }
    }
    newest
        .into_iter()
        .map(|((namespace, reason, object), (_, e))| {
            let count = e.count.filter(|n| *n > 1).map(|n| format!(" ×{n}")).unwrap_or_default();
            let shown = match (object.split_once('/'), namespace.filter(|_| all)) {
                (Some((kind, name)), Some(ns)) => format!("{kind}/{ns}/{name}"),
                _ => object.to_string(),
            };
            let cells = vec![
                e.cells[seen].clone(),
                format!("{reason}{count}"),
                model::columns::cut(&shown, OBJECT_WIDTH),
                e.cells.get(message).cloned().unwrap_or_default(),
            ];
            let uid = format!("{}/{reason}/{object}", namespace.unwrap_or_default());
            let mut row = Row::new(uid, e.namespace.clone(), e.name.clone(), cells)
                .with_created(e.created)
                .with_count(e.count);
            row.health = Health::Warn;
            row
        })
        .collect()
}

impl PulsesView {
    /// Folds the events again, keeping the cursor on its line.
    fn refold(&mut self, now: i64) {
        let rows = fold(&self.event_columns, &self.events, now, self.namespace.is_none());
        let table = &mut self.warnings.table;
        let gone: Vec<String> = table
            .rows()
            .filter(|old| !rows.iter().any(|r| r.uid == old.uid))
            .map(|r| r.uid.clone())
            .collect();
        table.apply(rows, &gone);
    }

    pub(crate) fn tables_mut(&mut self) -> impl Iterator<Item = &mut TableView> {
        self.tiles.iter_mut().map(|t| &mut t.view)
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
    /// `:pulses`: watches the tile kinds and the warnings, and asks for the
    /// nodes' use.
    pub(crate) fn open_pulses(&mut self) -> Vec<Effect> {
        self.leave();
        let mut effects = self.clear_stack();
        let namespace = self.namespace.clone();
        let mut tiles = Vec::new();
        for (name, label) in PULSE_KINDS {
            let Some(kind) = self
                .registry
                .kinds()
                .iter()
                .find(|k| k.group_matches(name) || k.qualified() == name)
                .cloned()
            else {
                continue;
            };
            // Argo CD apps count where they deploy to, not where they live.
            let deploys_to = namespace.clone().filter(|_| label == APPS);
            let own = kind.namespaced && deploys_to.is_none();
            let scope =
                Scope { namespace: if own { namespace.clone() } else { None }, ..Scope::default() };
            let (view, effect) = self.watched(kind, scope);
            effects.push(effect);
            tiles.push(Tile { label, view, breakdown: vec![], deploys_to });
        }
        let Some(events) = self.registry.resolve("events").cloned() else {
            self.flash_error("this cluster has no events".into());
            return effects;
        };
        let scope = Scope { namespace, labels: None, fields: Some("type=Warning".into()) };
        let (mut warnings, effect) = self.watched(events, scope);
        warnings.table =
            Table::new(["SEEN", "REASON", "OBJECT", "MESSAGE"].map(String::from).to_vec());
        warnings.table.sort_by(0);
        effects.extend([effect, Effect::Usage]);
        let focus = (!tiles.is_empty()).then_some(0);
        self.stack.push(View::Pulses(PulsesView {
            namespace: self.namespace.clone(),
            tiles,
            warnings,
            events: HashMap::new(),
            event_columns: vec![],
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
        let (width, height, chrome) = (self.width, self.height, self.chrome());
        let Some(View::Pulses(p)) = self.stack.last_mut() else { return vec![] };
        let columns = layout::pulse_layout(width, height, chrome, p.tiles.len()).columns;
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
        if let Some(ns) = &tile.deploys_to {
            // Exactly the apps counted, wherever they live.
            let mut names: Vec<String> =
                tile.view.table.rows().map(|r| regex_escape(&r.name)).collect();
            if names.is_empty() {
                if !tile.view.loading {
                    self.flash_info(format!("no Argo CD app deploys into {ns}"));
                }
                return vec![];
            }
            names.sort();
            let command = format!("{} all /^({})$", kind.qualified(), names.join("|"));
            return self.open_faulty(&command, warn + error > 0);
        }
        let scope = if kind.namespaced {
            p.namespace.clone().unwrap_or_else(|| "all".into())
        } else {
            String::new()
        };
        let command = format!("{} {scope}", kind.qualified());
        self.open_faulty(command.trim(), warn + error > 0)
    }

    /// Runs `command`; with `faults`, its table shows only those.
    fn open_faulty(&mut self, command: &str, faults: bool) -> Vec<Effect> {
        let effects = self.command(command);
        if faults && let Some(View::Table(t)) = self.stack.last_mut() {
            t.table.set_faults_only(true);
        }
        effects
    }

    /// `enter` on a warning: its object's table, filtered to it.
    fn open_warning_object(&mut self) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.stack.last() else { return vec![] };
        let Some(row) = p.warnings.table.selected() else { return vec![] };
        // The event's own cell: the one shown may be cut.
        let column = p.event_columns.iter().position(|c| c == "OBJECT");
        let event = p.events.values().find(|e| e.name == row.name && e.namespace == row.namespace);
        let Some(object) = column.zip(event).and_then(|(i, e)| e.cells.get(i)) else {
            return vec![];
        };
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
                let l = layout::pulse_layout(width, height, chrome, p.tiles.len());
                p.warnings.table.set_viewport(l.warning_rows);
            }
        }
    }

    /// What a watch behind Pulses sent, before it reaches a tile's table:
    /// warnings go to the fold, and the apps tile keeps the apps it counts.
    /// `Err` when there is nothing left for a table, with what to do.
    pub(crate) fn pulse_event(
        &mut self,
        id: crate::Id,
        event: WatchEvent,
    ) -> Result<WatchEvent, Vec<Effect>> {
        let now = self.now;
        let Some(p) = self.stack.iter_mut().find_map(|v| match v {
            View::Pulses(p) if p.watch_ids().contains(&id) => Some(p),
            _ => None,
        }) else {
            return Ok(event);
        };
        if p.warnings.watch_id() == Some(id) {
            if let WatchEvent::Stale(reason) = event {
                p.warnings.stale = Some(reason);
                return Err(vec![]);
            }
            p.warnings.stale = None;
            match event {
                WatchEvent::Columns(columns) => p.event_columns = columns,
                WatchEvent::Replace(rows) => {
                    p.events = rows.into_iter().map(|r| (r.uid.clone(), r)).collect();
                    p.warnings.loading = false;
                }
                WatchEvent::Changes { upserts, deletes } => {
                    for uid in &deletes {
                        p.events.remove(uid);
                    }
                    p.events.extend(upserts.into_iter().map(|r| (r.uid.clone(), r)));
                }
                WatchEvent::Stale(_) => {}
            }
            p.refold(now);
            return Err(vec![]);
        }
        let Some(tile) = p.tiles.iter_mut().find(|t| t.view.watch_id() == Some(id)) else {
            return Ok(event);
        };
        let Some(ns) = tile.deploys_to.clone() else { return Ok(event) };
        let counts = |r: &Row| r.deploys_to.as_ref() == Some(&ns);
        Ok(match event {
            WatchEvent::Replace(mut rows) => {
                rows.retain(counts);
                WatchEvent::Replace(rows)
            }
            // An app may have moved away.
            WatchEvent::Changes { upserts, mut deletes } => {
                let (upserts, others): (Vec<Row>, Vec<Row>) = upserts.into_iter().partition(counts);
                deletes.extend(others.into_iter().map(|r| r.uid));
                WatchEvent::Changes { upserts, deletes }
            }
            // Not allowed to list every namespace's: those that live here.
            WatchEvent::Stale(reason) if reason.to_lowercase().contains("forbidden") => {
                let Some(kind) = tile.view.kind().cloned() else { return Err(vec![]) };
                let scope = Scope { namespace: Some(ns), ..Scope::default() };
                let (view, effect) = self.watched(kind, scope);
                let tile = self.stack.iter_mut().find_map(|v| match v {
                    View::Pulses(p) => p.tiles.iter_mut().find(|t| t.view.watch_id() == Some(id)),
                    _ => None,
                });
                if let Some(tile) = tile {
                    (tile.view, tile.deploys_to) = (view, None);
                }
                return Err(vec![Effect::Stop(id), effect]);
            }
            other => other,
        })
    }

    /// Each second: warnings age out, and metrics are asked for as often as
    /// the tables do.
    pub(crate) fn pulse_tick(&mut self) -> Option<Effect> {
        let (now, ticks) = (self.now, self.ticks);
        let Some(View::Pulses(p)) = self.stack.last_mut() else { return None };
        if ticks.is_multiple_of(REFOLD_TICKS) {
            p.refold(now);
        }
        ticks.is_multiple_of(crate::METRICS_TICKS).then_some(Effect::Usage)
    }
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c.to_string() } else { format!("\\{c}") })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 100_000;

    fn columns() -> Vec<String> {
        ["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"].map(String::from).to_vec()
    }

    fn event(uid: &str, ago: i64, count: u64, reason: &str, object: &str, text: &str) -> Row {
        let cells = ["9s", "Warning", reason, object, text].map(String::from).to_vec();
        Row::new(uid, Some("shop".into()), uid, cells)
            .with_created(Some(NOW - ago))
            .with_count(Some(count))
    }

    fn folded(events: Vec<Row>, now: i64, all: bool) -> Vec<Vec<String>> {
        let events = events.into_iter().map(|r| (r.uid.clone(), r)).collect();
        let mut rows = fold(&columns(), &events, now, all);
        rows.sort_by(|a, b| a.uid.cmp(&b.uid));
        rows.into_iter().map(|r| r.cells[1..].to_vec()).collect()
    }

    #[test]
    fn the_same_reason_on_the_same_object_is_one_line_from_the_newest() {
        let events = vec![
            event("a", 300, 4, "Failed", "pod/web", "Failed to pull image"),
            event("b", 20, 7, "Failed", "pod/web", "ImagePullBackOff"),
            event("c", 90, 1, "Failed", "pod/api", "ErrImagePull"),
        ];
        assert_eq!(
            folded(events, NOW, false),
            [["Failed", "pod/api", "ErrImagePull"], ["Failed ×7", "pod/web", "ImagePullBackOff"]]
        );
    }

    #[test]
    fn warnings_leave_after_an_hour_and_all_namespaces_name_theirs() {
        let events = || vec![event("a", 3500, 1, "BackOff", "pod/web", "m")];
        assert_eq!(folded(events(), NOW, true), [["BackOff", "pod/shop/web", "m"]]);
        assert!(folded(events(), NOW + 101, true).is_empty());
    }
}
