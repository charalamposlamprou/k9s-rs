//! Pulses (`:pulses`): one watch per kind of object, counted by health, and
//! the Warning events of the last hour. The view owns its watches: each tile
//! has an id of its own, events for it are routed here, and they all stop
//! when the view goes.

use std::borrow::Cow;
use std::sync::Arc;

use super::keymap::Action;
use super::{App, Effect, View, ViewId};
use crate::cluster::WatchParams;
use crate::feed::WatchHealth;
use crate::model::columns::ColumnSet;
use crate::model::filter::Filter;
use crate::model::pulses::{TileKind, TileState, Warning, deploying_into, tally, warnings};
use crate::model::registry::{Registry, ResourceKind};
use crate::model::row::RowRef;
use crate::model::table::TableModel;

/// Tiles in a row before the drawing says otherwise.
const PER_ROW: usize = 4;

/// One watch's rows, as a table keeps them, and how the watch is doing.
pub struct TileFeed {
    /// The watch's id: its rows, columns and health arrive under it.
    pub watch: ViewId,
    /// The kind watched, for `enter` and `r`.
    pub resource: ResourceKind,
    pub model: TableModel,
    /// A dropped watch keeps its rows (drawn as stale); a refused one is
    /// `Forbidden`.
    pub health: WatchHealth,
}

impl TileFeed {
    /// A feed for `resource` under `watch`, and the watch that fills it: in
    /// `scope` (when the kind is namespaced), with `field_selector`.
    fn start(
        watch: ViewId,
        resource: ResourceKind,
        scope: Option<&String>,
        field_selector: Option<&str>,
    ) -> (Self, Effect) {
        let columns = Arc::new(ColumnSet::for_kind(&resource));
        let params = WatchParams {
            namespace: scope.filter(|_| resource.namespaced).cloned(),
            label_selector: None,
            field_selector: field_selector.map(str::to_owned),
        };
        let effect = Effect::Watch {
            view: watch,
            kind: Box::new(resource.clone()),
            params,
            columns: columns.clone(),
            count_pods: None,
        };
        let feed = Self { watch, resource, model: TableModel::new(columns), health: WatchHealth::Live };
        (feed, effect)
    }

    fn forbidden(&self) -> bool {
        matches!(self.health, WatchHealth::Forbidden { .. })
    }
}

/// One kind of object on the screen.
pub struct PulseTile {
    pub kind: TileKind,
    /// The id of its watch (the same as its feed's).
    pub watch: ViewId,
    pub feed: TileFeed,
    /// Argo CD apps in a namespace scope: the namespace whose apps it
    /// counts, by where they deploy (its watch is across namespaces).
    /// `None` counts every row the watch lists.
    pub into: Option<String>,
}

impl PulseTile {
    /// "Argo CD apps → shop" when it counts by destination, else the kind's.
    pub fn title(&self) -> String {
        match &self.into {
            Some(ns) => format!("{} → {ns}", self.kind.title()),
            None => self.kind.title().to_owned(),
        }
    }

    /// The rows it counts: its watch's, borrowed, unless it counts by
    /// destination.
    fn rows(&self) -> Cow<'_, [RowRef]> {
        let rows = self.feed.model.rows();
        match &self.into {
            Some(ns) => Cow::Owned(deploying_into(rows, ns)),
            None => Cow::Borrowed(rows),
        }
    }

    /// Where the tile stands as of `now` (Unix seconds).
    pub fn state(&self, now: i64) -> TileState {
        let f = &self.feed;
        if f.forbidden() {
            TileState::Forbidden
        } else if !f.model.loaded() {
            TileState::Loading
        } else {
            TileState::Ready(tally(self.kind, &f.model.columns, &self.rows(), f.model.usage(), now))
        }
    }
}

/// What `enter` acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseFocus {
    /// By index into the tiles.
    Tile(usize),
    /// By index into [`PulsesView::warnings`].
    Warning(usize),
}

/// `:pulses`: the tiles, in [`TileKind::ORDER`], those the cluster serves.
pub struct PulsesView {
    pub id: ViewId,
    /// `None` is all namespaces. Nodes are cluster-wide whatever it is.
    pub scope: Option<String>,
    pub tiles: Vec<PulseTile>,
    /// The Warning events in scope.
    pub events: TileFeed,
    pub focus: PulseFocus,
    /// Tiles in a row, as last drawn: what up and down move by.
    pub per_row: usize,
}

impl PulsesView {
    /// "pulses(shop)", "pulses(all)".
    pub fn title(&self) -> String {
        format!("pulses({})", self.scope.as_deref().unwrap_or("all"))
    }

    pub fn states(&self, now: i64) -> Vec<(TileKind, TileState)> {
        self.tiles.iter().map(|t| (t.kind, t.state(now))).collect()
    }

    /// The Warning events of the last hour, folded, newest first; none
    /// while they load or when they may not be listed.
    pub fn warnings(&self, now: i64) -> Vec<Warning> {
        let e = &self.events;
        if e.forbidden() || !e.model.loaded() {
            return Vec::new();
        }
        warnings(&e.model.columns, e.model.rows(), now)
    }

    /// Every watch the view runs.
    pub fn watch_ids(&self) -> Vec<ViewId> {
        self.tiles.iter().map(|t| t.watch).chain([self.events.watch]).collect()
    }

    /// The feed of watch `id`, if it is one of this view's.
    pub(super) fn feed_mut(&mut self, id: ViewId) -> Option<&mut TileFeed> {
        if self.events.watch == id {
            return Some(&mut self.events);
        }
        self.tiles.iter_mut().find(|t| t.watch == id).map(|t| &mut t.feed)
    }

    /// The nodes tile's feed, once it has listed, for usage polls.
    pub(super) fn nodes_loaded(&self) -> Option<ViewId> {
        self.tiles
            .iter()
            .find(|t| t.kind == TileKind::Nodes && t.feed.model.loaded() && !t.feed.forbidden())
            .map(|t| t.watch)
    }

    /// Moves the focus: left and right along the tiles, up and down a row
    /// of them, from the last row down into the `warnings`, and along them.
    fn step(&mut self, action: Action, warnings: usize) {
        use PulseFocus::{Tile, Warning};
        let (n, per) = (self.tiles.len(), self.per_row.max(1));
        let last = n.saturating_sub(1);
        self.clamp(warnings);
        self.focus = match (self.focus, action) {
            (Tile(i), Action::Left) => Tile(i.saturating_sub(1)),
            (Tile(i), Action::Right) => Tile((i + 1).min(last)),
            (Tile(i), Action::Down) if i + per < n => Tile(i + per),
            (Tile(i), Action::Down) if i / per < last / per => Tile(last),
            (Tile(_), Action::Down) if warnings > 0 => Warning(0),
            (Tile(i), Action::Up) if i >= per => Tile(i - per),
            (Warning(0), Action::Up) => Tile(last),
            (Warning(j), Action::Up) => Warning(j - 1),
            (Warning(j), Action::Down) => Warning((j + 1).min(warnings - 1)),
            (_, Action::Top) => Tile(0),
            (_, Action::Bottom) if warnings > 0 => Warning(warnings - 1),
            (_, Action::Bottom) => Tile(last),
            (f, _) => f,
        };
    }
}

impl PulsesView {
    /// Warnings expire and tiles go: a focus past them is on the last
    /// warning (or the last tile).
    fn clamp(&mut self, warnings: usize) {
        let last = self.tiles.len().saturating_sub(1);
        self.focus = match self.focus {
            PulseFocus::Warning(_) if warnings == 0 => PulseFocus::Tile(last),
            PulseFocus::Warning(j) => PulseFocus::Warning(j.min(warnings - 1)),
            PulseFocus::Tile(i) => PulseFocus::Tile(i.min(last)),
        };
    }
}

/// The kind a tile watches, as the cluster serves it; `None` leaves the
/// tile out (Argo CD and Rollouts only when their CRDs are served, as
/// `:apps` and `:rollouts` decide).
fn tile_resource(registry: &Registry, kind: TileKind) -> Option<ResourceKind> {
    let (group, name) = match kind {
        TileKind::Nodes => ("", "Node"),
        TileKind::Pods => ("", "Pod"),
        TileKind::Deployments => ("apps", "Deployment"),
        TileKind::StatefulSets => ("apps", "StatefulSet"),
        TileKind::DaemonSets => ("apps", "DaemonSet"),
        TileKind::Jobs => ("batch", "Job"),
        TileKind::CronJobs => ("batch", "CronJob"),
        TileKind::Pvcs => ("", "PersistentVolumeClaim"),
        TileKind::ArgoApps if registry.has_applications() => ("argoproj.io", "Application"),
        TileKind::Rollouts if registry.has_rollouts() => ("argoproj.io", "Rollout"),
        TileKind::ArgoApps | TileKind::Rollouts => return None,
    };
    registry.lookup_kind(group, name).cloned()
}

/// A tile of `kind` in `scope`, watched under `watch`, and the watch: the
/// Argo CD apps tile, in a namespace, watches Applications in all of them
/// and counts those deploying into it.
fn start_tile(watch: ViewId, kind: TileKind, resource: ResourceKind, scope: Option<&String>) -> (PulseTile, Effect) {
    let into = scope.filter(|_| kind == TileKind::ArgoApps).cloned();
    let watch_scope = if into.is_some() { None } else { scope };
    let (feed, effect) = TileFeed::start(watch, resource, watch_scope, None);
    (PulseTile { kind, watch: feed.watch, feed, into }, effect)
}

impl App {
    /// `:pulses`: the view on top of what is open, its watches started; on
    /// a pulses view, that one read again (never a second copy).
    pub(super) fn open_pulses(&mut self) -> Vec<Effect> {
        if matches!(self.views.last(), Some(View::Pulses(_))) {
            let scope = self.namespace.clone();
            if let Some(View::Pulses(p)) = self.views.last_mut() {
                p.scope = scope;
            }
            return self.pulses_refresh();
        }
        let id = self.next_id();
        let scope = self.namespace.clone();
        let (tiles, events, effects) = self.pulse_feeds(scope.as_ref());
        self.views.push(View::Pulses(PulsesView {
            id,
            scope,
            tiles,
            events,
            focus: PulseFocus::Tile(0),
            per_row: PER_ROW,
        }));
        self.dirty = true;
        effects
    }

    /// A tile per kind served and the warnings, each a new watch with an id
    /// of its own.
    fn pulse_feeds(&mut self, scope: Option<&String>) -> (Vec<PulseTile>, TileFeed, Vec<Effect>) {
        let mut effects = Vec::new();
        let mut tiles = Vec::new();
        for kind in TileKind::ORDER {
            let Some(resource) = tile_resource(&self.registry, kind) else { continue };
            let (tile, watch) = start_tile(self.next_id(), kind, resource, scope);
            effects.push(watch);
            tiles.push(tile);
        }
        let events = (self.registry.lookup_kind("", "Event").cloned())
            .unwrap_or_else(|| Registry::builtin().lookup("events").cloned().expect("builtin"));
        // Only the warnings are read: on a busy cluster most events are Normal.
        let (events, watch) = TileFeed::start(self.next_id(), events, scope, Some("type=Warning"));
        effects.push(watch);
        (tiles, events, effects)
    }

    /// After discovery (a context switch opens pulses on the builtin kinds):
    /// in every pulses view, a tile for each kind now served that has none,
    /// in its place, and the tiles of kinds no longer served stopped. The
    /// focus stays on its tile.
    pub(super) fn sync_pulse_tiles(&mut self) -> Vec<Effect> {
        let wanted: Vec<(TileKind, ResourceKind)> =
            TileKind::ORDER.into_iter().filter_map(|k| tile_resource(&self.registry, k).map(|r| (k, r))).collect();
        let order = |k: TileKind| TileKind::ORDER.iter().position(|o| *o == k);
        let mut effects = Vec::new();
        for i in 0..self.views.len() {
            let View::Pulses(p) = &mut self.views[i] else { continue };
            let focused = match p.focus {
                PulseFocus::Tile(t) => p.tiles.get(t).map(|t| t.kind),
                PulseFocus::Warning(_) => None,
            };
            p.tiles.retain(|t| {
                let keep = wanted.iter().any(|(k, _)| *k == t.kind);
                if !keep {
                    effects.push(Effect::Unwatch(t.watch));
                }
                keep
            });
            let missing: Vec<(TileKind, ResourceKind)> =
                wanted.iter().filter(|(k, _)| !p.tiles.iter().any(|t| t.kind == *k)).cloned().collect();
            let scope = p.scope.clone();
            let mut added = Vec::new();
            for (kind, resource) in missing {
                let (tile, watch) = start_tile(self.next_id(), kind, resource, scope.as_ref());
                effects.push(watch);
                added.push(tile);
            }
            let View::Pulses(p) = &mut self.views[i] else { continue };
            if added.is_empty() && p.tiles.len() == wanted.len() {
                continue;
            }
            p.tiles.extend(added);
            p.tiles.sort_by_key(|t| order(t.kind));
            if let Some(i) = focused.and_then(|k| p.tiles.iter().position(|t| t.kind == k)) {
                p.focus = PulseFocus::Tile(i);
            } else if let PulseFocus::Tile(i) = p.focus {
                p.focus = PulseFocus::Tile(i.min(p.tiles.len().saturating_sub(1)));
            }
            self.dirty = true;
        }
        effects
    }

    /// The feed of the pulses watch `id`, in any pulses view open.
    pub(super) fn tile_feed(&mut self, id: ViewId) -> Option<&mut TileFeed> {
        self.views.iter_mut().find_map(|v| match v {
            View::Pulses(p) => p.feed_mut(id),
            _ => None,
        })
    }

    pub(super) fn pulses_action(&mut self, action: Action) -> Vec<Effect> {
        let now = self.now;
        let Some(View::Pulses(p)) = self.views.last_mut() else { return Vec::new() };
        match action {
            Action::Back => return self.back(),
            Action::Left | Action::Right | Action::Up | Action::Down | Action::Top | Action::Bottom => {
                let warnings = p.warnings(now).len();
                p.step(action, warnings);
            }
            Action::Enter => return self.pulses_enter(),
            Action::Refresh => return self.pulses_refresh(),
            Action::Namespace(n) => return self.pulses_namespace(n),
            _ => {}
        }
        Vec::new()
    }

    /// The pulses watch `id` was refused. An Argo CD apps tile counting by
    /// destination falls back to the Applications in its namespace, under a
    /// new id (a late answer to the old watch lands nowhere); `None` if
    /// `id` is no such tile, which then shows `no access`.
    pub(super) fn pulses_refused(&mut self, id: ViewId) -> Option<Vec<Effect>> {
        let (i, tile) = self.views.iter().enumerate().find_map(|(i, v)| match v {
            View::Pulses(p) => p.tiles.iter().find(|t| t.watch == id && t.into.is_some()).map(|t| (i, t)),
            _ => None,
        })?;
        let (kind, resource, scope) = (tile.kind, tile.feed.resource.clone(), tile.into.clone());
        let watch = self.next_id();
        let (feed, effect) = TileFeed::start(watch, resource, scope.as_ref(), None);
        let View::Pulses(p) = &mut self.views[i] else { return None };
        let tile = p.tiles.iter_mut().find(|t| t.watch == id)?;
        *tile = PulseTile { kind, watch, feed, into: None };
        self.dirty = true;
        Some(vec![Effect::Unwatch(id), effect])
    }

    /// `0`-`9`: the namespace scope switched as tables switch it (`0` all,
    /// `1`-`9` the namespaces beside the breadcrumb), and the pulses read
    /// again in it, in place; the focus stays on its tile.
    fn pulses_namespace(&mut self, n: u8) -> Vec<Effect> {
        let ns = match n {
            0 => None,
            n => match self.favorites.get(n as usize - 1) {
                Some(ns) => Some(ns.clone()),
                None => return Vec::new(),
            },
        };
        self.namespace = ns.clone();
        let Some(View::Pulses(p)) = self.views.last_mut() else { return Vec::new() };
        if p.scope == ns {
            return Vec::new();
        }
        p.scope = ns;
        self.pulses_refresh()
    }

    /// `r`: every watch stopped and started again under a new id (so a late
    /// answer to an old one lands nowhere); the tiles load again.
    fn pulses_refresh(&mut self) -> Vec<Effect> {
        let Some(View::Pulses(p)) = self.views.last() else { return Vec::new() };
        let mut effects: Vec<Effect> = p.watch_ids().into_iter().map(Effect::Unwatch).collect();
        let scope = p.scope.clone();
        let (tiles, events, started) = self.pulse_feeds(scope.as_ref());
        effects.extend(started);
        if let Some(View::Pulses(p)) = self.views.last_mut() {
            let focused = match p.focus {
                PulseFocus::Tile(i) => p.tiles.get(i).map(|t| t.kind),
                PulseFocus::Warning(_) => None,
            };
            p.tiles = tiles;
            p.events = events;
            if let Some(i) = focused.and_then(|k| p.tiles.iter().position(|t| t.kind == k)) {
                p.focus = PulseFocus::Tile(i);
            } else if let PulseFocus::Tile(i) = p.focus {
                p.focus = PulseFocus::Tile(i.min(p.tiles.len().saturating_sub(1)));
            }
        }
        self.dirty = true;
        effects
    }

    /// `enter`: on a tile, its kind's table in the same scope, faults only
    /// when the tile has failing or progressing rows (the Argo CD apps
    /// tile counting by destination: `:apps` in all namespaces, filtered to
    /// the apps it counts); on a warning, its object's table, filtered to it.
    fn pulses_enter(&mut self) -> Vec<Effect> {
        let now = self.now;
        let Some(View::Pulses(p)) = self.views.last_mut() else { return Vec::new() };
        let warnings = p.warnings(now);
        p.clamp(warnings.len());
        match p.focus {
            PulseFocus::Tile(i) => {
                let Some(tile) = p.tiles.get(i) else { return Vec::new() };
                let faults = matches!(tile.state(now), TileState::Ready(t) if t.warn + t.error > 0);
                let (resource, scope) = (tile.feed.resource.clone(), p.scope.clone());
                // By destination: exactly the apps counted, by name alone,
                // across namespaces; nothing while they load or if none.
                let filter = match &tile.into {
                    Some(_) if !tile.feed.model.loaded() || tile.feed.forbidden() => return Vec::new(),
                    Some(ns) => match Filter::names(tile.rows().iter().map(|r| r.name.clone())) {
                        Some(f) => Some(f),
                        None => {
                            let text = format!("no Argo CD apps deploy into {ns}");
                            self.flash_info(text);
                            return Vec::new();
                        }
                    },
                    None => None,
                };
                let scope = if filter.is_some() { None } else { scope };
                let effect = self.push_table(resource, scope, None, None);
                if let Some(t) = self.top_table() {
                    t.model.set_faults_only(faults);
                    if filter.is_some() {
                        t.model.set_filter_to(filter);
                    }
                }
                vec![effect]
            }
            PulseFocus::Warning(j) => {
                let Some(w) = warnings.into_iter().nth(j) else { return Vec::new() };
                let namespace = Some(w.namespace).filter(|ns| !ns.is_empty());
                let Some((kind, name)) = w.object.split_once('/') else { return Vec::new() };
                let Some(kind) = self.registry.lookup(kind).cloned() else {
                    self.flash_info(format!("{kind} isn't served by this cluster"));
                    return Vec::new();
                };
                let filter = format!("^{}$", regex::escape(name));
                let effect = self.push_table(kind, namespace, None, None);
                if let Some(t) = self.top_table() {
                    t.model.set_filter(&filter);
                }
                vec![effect]
            }
        }
    }
}
