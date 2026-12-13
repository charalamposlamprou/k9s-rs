//! A table's rows with their sorted (and later filtered) order, the
//! selection and the scroll position. The order is recomputed only when rows
//! or sorting change, never per frame. The selection follows the row's key,
//! so live updates don't move the cursor to another object.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::columns::{ColKind, ColumnSet, split_op};
use super::filter::Filter;
use super::row::{Health, Row, RowRef};
use crate::cluster::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Namespace,
    Name,
    /// Index into the column set.
    Column(usize),
    /// As the rows came: an app's resources, problems first.
    Given,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

/// How long a changed row stays highlighted.
pub const HIGHLIGHT_FOR: Duration = Duration::from_secs(3);

/// The cells whose change counts as a row changing (when the kind has them).
const WATCHED: [&str; 3] = ["STATUS", "READY", "RESTARTS"];

/// Widest a column grows before its cells are cut.
const MAX_WIDTH: usize = 60;
/// What ` (` + an age such as `9m59s` + ` ago)` adds to a RESTARTS cell.
pub const RESTART_AGE: usize = 14;

/// Current CPU (millicores) and memory (bytes) use by namespace, then name
/// (a node's namespace is empty): two levels, so a row is looked up by
/// `&str`s without building a key.
pub type UsageMap = HashMap<String, HashMap<String, (u64, u64)>>;

/// Wide enough for `1023Mi`; the metric columns' width.
const METRIC_WIDTH: usize = 6;

pub struct TableModel {
    pub columns: Arc<ColumnSet>,
    rows: Vec<RowRef>,
    /// Indexes into `rows`, in display order.
    order: Vec<u32>,
    sort: Sort,
    filter: Option<Filter>,
    /// Only rows that need attention (Warn or Error).
    faults_only: bool,
    cursor: usize,
    selected: Option<String>,
    offset: usize,
    /// NAMESPACE, NAME, then one per column.
    widths: Vec<usize>,
    loaded: bool,
    /// Usage from metrics.k8s.io; `None` while it isn't known or isn't
    /// served, and then the metric columns have no width: they are not
    /// drawn, not even as dashes.
    usage: Option<Box<UsageMap>>,
    /// Marks and change times, by row key.
    by_key: Box<ByKey>,
}

/// Boxed, so a table model (and with it a `View`) stays small.
#[derive(Default)]
struct ByKey {
    /// Keys of the marked rows. A key outlives sorting, filtering and new
    /// snapshots; one whose row is gone is simply not counted.
    marked: HashSet<String>,
    /// The row last marked, where a range starts.
    anchor: Option<String>,
    /// When each recently changed row changed. Entries expire after
    /// [`HIGHLIGHT_FOR`] and are dropped by [`TableModel::prune`].
    changed_at: HashMap<String, Instant>,
}

impl TableModel {
    pub fn new(columns: Arc<ColumnSet>) -> Self {
        let mut m = Self {
            columns,
            rows: Vec::new(),
            order: Vec::new(),
            sort: Sort { key: SortKey::Name, desc: false },
            filter: None,
            faults_only: false,
            cursor: 0,
            selected: None,
            offset: 0,
            widths: Vec::new(),
            loaded: false,
            usage: None,
            by_key: Box::default(),
        };
        m.measure();
        m
    }

    /// A full snapshot (a list or relist): replaces the rows and marks
    /// nothing as changed.
    pub fn set_rows(&mut self, rows: Vec<RowRef>) {
        self.rows = rows;
        self.loaded = true;
        self.measure();
        self.reorder();
    }

    /// Sets the usage of the rows (`None`: not known or not served, which
    /// hides the metric columns). Rows without an entry show `-`.
    pub fn set_usage(&mut self, usage: Option<&[Usage]>) {
        let shown = self.usage.is_some();
        self.usage = usage.map(|list| {
            let mut map = UsageMap::new();
            for u in list {
                map.entry(u.namespace.clone()).or_default().insert(u.name.clone(), (u.cpu_milli, u.mem_bytes));
            }
            Box::new(map)
        });
        if shown != self.usage.is_some() {
            self.measure();
        }
        if self.usage.is_none() && self.sorts_by_metric() {
            // The sort key would be invisible: back to the default.
            self.sort = Sort { key: SortKey::Name, desc: false };
            self.reorder();
        } else if self.sorts_by_metric() {
            self.reorder();
        }
    }

    /// Whether the rows are sorted by a metric column, whose order moves
    /// with the usage.
    fn sorts_by_metric(&self) -> bool {
        match self.sort.key {
            SortKey::Column(i) => self.columns.columns.get(i).is_some_and(|c| c.kind.is_metric()),
            _ => false,
        }
    }

    /// Takes the usage out, for a table that replaces this one (a namespace
    /// switch keeps the columns in place until its first poll). This table
    /// is about to be dropped, so it is not laid out again.
    pub fn take_usage(&mut self) -> Option<Box<UsageMap>> {
        self.usage.take()
    }

    /// The counterpart of [`Self::take_usage`].
    pub fn restore_usage(&mut self, usage: Option<Box<UsageMap>>) {
        self.usage = usage;
        self.measure();
        if self.sorts_by_metric() {
            self.reorder();
        }
    }

    /// The usage, by namespace then name, when known.
    pub fn usage(&self) -> Option<&UsageMap> {
        self.usage.as_deref()
    }

    /// Whether usage is known, so the metric columns are drawn.
    pub fn has_usage(&self) -> bool {
        self.usage.is_some()
    }

    /// What a metric column shows for `row`: millicores, bytes, or for the
    /// percentage columns tenths of a percent. `None` without usage for the
    /// row (or, for a percentage, without the node's allocatable).
    pub fn metric(&self, row: &Row, kind: ColKind) -> Option<u64> {
        let (cpu, mem) = *self.usage.as_ref()?.get(&row.namespace)?.get(&row.name)?;
        let share = |used: u64, total: u64| (total > 0).then(|| (used as u128 * 1000 / total as u128) as u64);
        match kind {
            ColKind::Cpu => Some(cpu),
            ColKind::Mem => Some(mem),
            ColKind::CpuPct => share(cpu, row.allocatable?.0),
            ColKind::MemPct => share(mem, row.allocatable?.1),
            _ => None,
        }
    }

    /// Rows after live changes: like [`Self::set_rows`], and a row that is
    /// new, or whose STATUS, READY or RESTARTS changed, is recent as of
    /// `now`. Before the first snapshot nothing counts as new.
    pub fn apply_rows(&mut self, rows: Vec<RowRef>, now: Instant) {
        if self.loaded {
            let watched: Vec<usize> = WATCHED.iter().filter_map(|n| self.column(n)).collect();
            let old: HashMap<&str, &RowRef> = self.rows.iter().map(|r| (r.key.as_str(), r)).collect();
            for r in &rows {
                let changed = match old.get(r.key.as_str()) {
                    None => true,
                    Some(o) => watched.iter().any(|&i| o.cells.get(i) != r.cells.get(i)),
                };
                if changed {
                    self.by_key.changed_at.insert(r.key.clone(), now);
                }
            }
        }
        self.set_rows(rows);
    }

    /// Whether the row with `key` changed less than [`HIGHLIGHT_FOR`] before `now`.
    pub fn recent(&self, key: &str, now: Instant) -> bool {
        self.by_key.changed_at.get(key).is_some_and(|&at| now.saturating_duration_since(at) < HIGHLIGHT_FOR)
    }

    /// Forgets changes that are no longer recent.
    pub fn prune(&mut self, now: Instant) {
        if !self.by_key.changed_at.is_empty() {
            self.by_key.changed_at.retain(|_, &mut at| now.saturating_duration_since(at) < HIGHLIGHT_FOR);
        }
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn total(&self) -> usize {
        self.rows.len()
    }

    /// Every row, filtered out or not, in no particular order.
    pub fn rows(&self) -> &[RowRef] {
        &self.rows
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    /// Sorts by `key`; sorting by the current key again flips the direction.
    pub fn sort_by(&mut self, key: SortKey) {
        self.sort = if self.sort.key == key { Sort { key, desc: !self.sort.desc } } else { Sort { key, desc: false } };
        self.reorder();
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if sort != self.sort {
            self.sort = sort;
            self.reorder();
        }
    }

    pub fn filter(&self) -> Option<&Filter> {
        self.filter.as_ref()
    }

    /// Filters the rows; an empty string clears the filter.
    pub fn set_filter(&mut self, raw: &str) {
        self.set_filter_to(Filter::new(raw));
    }

    /// Filters the rows by `filter` as built (one a view sets, such as
    /// [`Filter::names`], kept as it is); `None` clears it.
    pub fn set_filter_to(&mut self, filter: Option<Filter>) {
        if filter != self.filter {
            self.filter = filter;
            self.reorder();
        }
    }

    pub fn faults_only(&self) -> bool {
        self.faults_only
    }

    /// Shows only rows that are Warn or Error; composes with the filter.
    pub fn set_faults_only(&mut self, on: bool) {
        if on != self.faults_only {
            self.faults_only = on;
            self.reorder();
        }
    }

    /// The column to sort by for a header name, e.g. "STATUS".
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.columns.iter().position(|c| c.name == name)
    }

    pub fn widths(&self) -> &[usize] {
        &self.widths
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selected(&self) -> Option<&RowRef> {
        self.order.get(self.cursor).map(|&i| &self.rows[i as usize])
    }

    /// Marks (or unmarks) the row under the cursor and moves down, so
    /// holding the key walks down a list.
    pub fn toggle_mark(&mut self) {
        let Some(key) = self.selected().map(|r| r.key.clone()) else { return };
        if self.by_key.marked.remove(&key) {
            self.by_key.anchor = None;
        } else {
            self.by_key.marked.insert(key.clone());
            self.by_key.anchor = Some(key);
        }
        self.move_by(1);
    }

    /// Marks every row from the last marked one to the cursor, both
    /// included (just the cursor row when nothing was marked or the anchor
    /// is hidden), in the order shown.
    pub fn mark_range(&mut self) {
        let Some(key) = self.selected().map(|r| r.key.clone()) else { return };
        let from = self
            .by_key
            .anchor
            .as_ref()
            .and_then(|a| self.order.iter().position(|&i| &self.rows[i as usize].key == a))
            .unwrap_or(self.cursor);
        let (lo, hi) = (from.min(self.cursor), from.max(self.cursor));
        for &i in &self.order[lo..=hi] {
            self.by_key.marked.insert(self.rows[i as usize].key.clone());
        }
        self.by_key.anchor = Some(key);
    }

    pub fn clear_marks(&mut self) {
        self.by_key.marked.clear();
        self.by_key.anchor = None;
    }

    pub fn is_marked(&self, row: &RowRef) -> bool {
        self.by_key.marked.contains(&row.key)
    }

    /// The marked rows that are shown, in display order. Marked rows that
    /// are filtered out or gone are left out, so what a bulk action touches
    /// is what the table shows.
    pub fn marked_rows(&self) -> Vec<RowRef> {
        if self.by_key.marked.is_empty() {
            return Vec::new();
        }
        self.order
            .iter()
            .map(|&i| &self.rows[i as usize])
            .filter(|r| self.by_key.marked.contains(&r.key))
            .cloned()
            .collect()
    }

    pub fn marked_count(&self) -> usize {
        if self.by_key.marked.is_empty() {
            return 0;
        }
        self.order.iter().filter(|&&i| self.by_key.marked.contains(&self.rows[i as usize].key)).count()
    }

    /// Keeps the marks and change highlights of a model this one replaces
    /// (new columns, same rows).
    pub fn inherit_marks(&mut self, from: &mut TableModel) {
        std::mem::swap(&mut self.by_key, &mut from.by_key);
    }

    pub fn row(&self, pos: usize) -> Option<&RowRef> {
        self.order.get(pos).map(|&i| &self.rows[i as usize])
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.order.is_empty() {
            return;
        }
        let last = self.order.len() as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
        self.remember();
    }

    pub fn move_to(&mut self, pos: usize) {
        if !self.order.is_empty() {
            self.cursor = pos.min(self.order.len() - 1);
            self.remember();
        }
    }

    pub fn move_to_end(&mut self) {
        self.move_to(usize::MAX);
    }

    /// The first row to draw so that the cursor is in a window of `height`
    /// rows, scrolling as little as possible.
    pub fn scroll(&mut self, height: usize) -> usize {
        if height == 0 {
            return self.offset;
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        self.offset = self.offset.min(self.order.len().saturating_sub(height));
        self.offset
    }

    fn remember(&mut self) {
        self.selected = self.selected().map(|r| r.key.clone());
    }

    fn measure(&mut self) {
        let cols = &self.columns.columns;
        let mut w = vec!["NAMESPACE".len(), "NAME".len()];
        w.extend(cols.iter().map(|c| c.name.len().max(if c.kind == ColKind::Age { 5 } else { 0 })));
        let restarts = cols.iter().position(|c| c.name == "RESTARTS").map(|i| i + 2);
        for r in &self.rows {
            w[0] = w[0].max(r.namespace.chars().count());
            w[1] = w[1].max(r.name.chars().count());
            for (i, c) in r.cells.iter().enumerate() {
                if let Some(slot) = w.get_mut(i + 2) {
                    // An operation is drawn as its phase and an age, not the time in the cell.
                    let op = if cols[i].kind == ColKind::Op { split_op(c) } else { None };
                    let n = match op {
                        Some((phase, _)) => phase.chars().count() + 1 + 5,
                        None => c.chars().count(),
                    };
                    *slot = (*slot).max(n);
                }
            }
            // A restart's age is drawn after the count: room for it, fixed so
            // the column doesn't shift as time passes.
            if let (Some(i), Some(_)) = (restarts, r.last_restart()) {
                let n = r.cells.get(i - 2).map_or(0, |c| c.chars().count());
                if n > 0 {
                    w[i] = w[i].max(n + RESTART_AGE);
                }
            }
        }
        // +2: room for the sort arrow next to the header.
        let mut w: Vec<usize> = w.into_iter().map(|x| (x + 2).min(MAX_WIDTH)).collect();
        for (i, c) in cols.iter().enumerate() {
            if c.kind.is_metric() {
                w[i + 2] = if self.usage.is_some() { c.name.len().max(METRIC_WIDTH) + 2 } else { 0 };
            }
        }
        self.widths = w;
    }

    fn reorder(&mut self) {
        let (rows, cols, sort) = (&self.rows, &self.columns.columns, self.sort);
        // The sort key of each row when sorting by a metric column.
        let metric_kind = match sort.key {
            SortKey::Column(i) => cols.get(i).map(|c| c.kind).filter(|k| k.is_metric()),
            _ => None,
        };
        let metrics: Vec<Option<u64>> = match metric_kind {
            Some(k) => rows.iter().map(|r| self.metric(r, k)).collect(),
            None => Vec::new(),
        };
        self.order.clear();
        let (filter, faults_only) = (&self.filter, self.faults_only);
        self.order.extend((0..rows.len() as u32).filter(|&i| {
            let r = &rows[i as usize];
            (!faults_only || matches!(r.health, Health::Warn | Health::Error))
                && filter.as_ref().is_none_or(|f| f.matches(r, cols))
        }));
        self.order.sort_unstable_by(|&a, &b| {
            let (ia, ib) = (a as usize, b as usize);
            let (a, b) = (&rows[ia], &rows[ib]);
            let primary = match sort.key {
                SortKey::Column(_) if metric_kind.is_some() => match (metrics[ia], metrics[ib]) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    // No usage (yet) sorts last either way.
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, None) => std::cmp::Ordering::Equal,
                },
                SortKey::Given => ia.cmp(&ib),
                SortKey::Namespace => a.namespace.cmp(&b.namespace),
                // A context sorts by its alias, the name the picker shows.
                SortKey::Name => sort_name(a).cmp(sort_name(b)),
                SortKey::Column(i) => match cols.get(i).map(|c| c.kind) {
                    Some(ColKind::Age) => {
                        let creation = cols[i].is_creation();
                        match (a.time(i, creation), b.time(i, creation)) {
                            // Ascending age: youngest, i.e. most recently created, first.
                            (Some(x), Some(y)) => y.cmp(&x),
                            // A missing time (never scheduled) sorts last either way.
                            (None, Some(_)) => return std::cmp::Ordering::Greater,
                            (Some(_), None) => return std::cmp::Ordering::Less,
                            (None, None) => std::cmp::Ordering::Equal,
                        }
                    }
                    Some(ColKind::Op) => match (op_time(&a.cells[i]), op_time(&b.cells[i])) {
                        // Most recent first; no operation sorts last either way.
                        (Some(x), Some(y)) => y.cmp(&x),
                        (None, Some(_)) => return std::cmp::Ordering::Greater,
                        (Some(_), None) => return std::cmp::Ordering::Less,
                        (None, None) => std::cmp::Ordering::Equal,
                    },
                    Some(ColKind::Number) => number(&a.cells[i]).cmp(&number(&b.cells[i])),
                    _ => a.cells.get(i).cmp(&b.cells.get(i)),
                },
            };
            let primary = if sort.desc { primary.reverse() } else { primary };
            primary.then_with(|| a.namespace.cmp(&b.namespace)).then_with(|| a.name.cmp(&b.name))
        });
        self.cursor = match &self.selected {
            Some(key) => self.order.iter().position(|&i| &rows[i as usize].key == key).unwrap_or(self.cursor),
            None => 0,
        };
        self.cursor = self.cursor.min(self.order.len().saturating_sub(1));
        self.remember();
    }
}

/// What a row sorts by on NAME: a context's alias, else its name.
fn sort_name(row: &Row) -> &str {
    row.alias.as_ref().unwrap_or(&row.name)
}

fn op_time(cell: &str) -> Option<i64> {
    split_op(cell).map(|(_, t)| t)
}

/// The leading number of a cell ("12", "3 (5m ago)"); non-numbers sort first.
fn number(cell: &str) -> i64 {
    let digits: &str = &cell[..cell.find(|c: char| !c.is_ascii_digit()).unwrap_or(cell.len())];
    digits.parse().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::columns::ColumnSet;
    use crate::model::row::Row;
    use std::time::Duration;

    pub fn row(ns: &str, name: &str, created: i64) -> RowRef {
        Arc::new(Row {
            key: format!("{ns}/{name}"),
            namespace: ns.into(),
            name: name.into(),
            cells: vec![String::new()].into(),
            created: Some(created),
            ..Row::default()
        })
    }

    impl Row {
        fn with(mut self, name: &str) -> Row {
            self.key = name.into();
            self.name = name.into();
            self.cells = vec![String::new()].into();
            self
        }
    }

    fn model(rows: Vec<RowRef>) -> TableModel {
        let kind = crate::model::registry::Registry::builtin().lookup("sa").unwrap().clone();
        let mut m = TableModel::new(Arc::new(ColumnSet::for_kind(&kind)));
        m.set_rows(rows);
        m
    }

    fn names(m: &TableModel) -> Vec<&str> {
        (0..m.len()).map(|i| m.row(i).unwrap().name.as_str()).collect()
    }

    fn health_row(name: &str, health: crate::model::row::Health) -> RowRef {
        Arc::new(Row { health, ..Row::default() }.with(name))
    }

    #[test]
    fn a_missing_last_schedule_sorts_last_both_ways() {
        let kind = crate::model::registry::Registry::builtin().lookup("cj").unwrap().clone();
        let mut m = TableModel::new(Arc::new(ColumnSet::for_kind(&kind)));
        let cj = |name: &str, last: &str| {
            let cells = vec!["* * * * *".into(), "false".into(), "0".into(), last.to_string(), String::new()];
            Arc::new(Row {
                key: name.into(),
                name: name.into(),
                cells: cells.into(),
                created: Some(1),
                ..Row::default()
            })
        };
        m.set_rows(vec![cj("never", ""), cj("old", "100"), cj("new", "200")]);
        let col = m.column("LAST SCHEDULE").unwrap();
        m.sort_by(SortKey::Column(col));
        assert_eq!(names(&m), vec!["new", "old", "never"]);
        m.sort_by(SortKey::Column(col));
        assert_eq!(names(&m), vec!["old", "new", "never"], "descending: still last");
    }

    fn usage(ns: &str, name: &str, cpu_milli: u64, mem_bytes: u64) -> Usage {
        Usage { namespace: ns.into(), name: name.into(), cpu_milli, mem_bytes }
    }

    fn pod_model(names: &[&str]) -> TableModel {
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        let mut m = TableModel::new(Arc::new(ColumnSet::for_kind(&kind)));
        let rows = names
            .iter()
            .map(|n| {
                let cells = vec![String::new(); m.columns.columns.len()];
                Arc::new(Row {
                    key: n.to_string(),
                    namespace: "shop".into(),
                    name: n.to_string(),
                    cells: cells.into(),
                    ..Row::default()
                })
            })
            .collect();
        m.set_rows(rows);
        m
    }

    #[test]
    fn the_metric_columns_have_no_width_until_usage_is_known() {
        let mut m = pod_model(&["a"]);
        let (cpu, mem) = (m.column("CPU").unwrap(), m.column("MEM").unwrap());
        assert!(cpu < m.column("AGE").unwrap() && m.column("RESTARTS").unwrap() < cpu, "between RESTARTS and AGE");
        assert_eq!((m.widths()[cpu + 2], m.widths()[mem + 2]), (0, 0), "not drawn, not even as dashes");
        m.set_usage(Some(&[]));
        assert!(m.widths()[cpu + 2] >= 6 && m.widths()[mem + 2] >= 6, "an empty list is still served");
        m.set_usage(None);
        assert_eq!(m.widths()[cpu + 2], 0, "hidden again");
    }

    #[test]
    fn a_row_without_usage_sorts_last_both_ways() {
        let mut m = pod_model(&["idle", "busy", "calm", "new"]);
        m.set_usage(Some(&[
            usage("shop", "busy", 900, 1 << 30),
            usage("shop", "calm", 100, 2 << 30),
            usage("shop", "idle", 0, 0),
        ]));
        let (cpu, mem) = (m.column("CPU").unwrap(), m.column("MEM").unwrap());
        m.sort_by(SortKey::Column(cpu));
        assert_eq!(names(&m), vec!["idle", "calm", "busy", "new"]);
        m.sort_by(SortKey::Column(cpu));
        assert_eq!(names(&m), vec!["busy", "calm", "idle", "new"], "descending: `new` has no usage yet, still last");
        m.sort_by(SortKey::Column(mem));
        assert_eq!(names(&m), vec!["idle", "busy", "calm", "new"]);
        m.sort_by(SortKey::Column(mem));
        assert_eq!(names(&m), vec!["calm", "busy", "idle", "new"]);
    }

    #[test]
    fn new_usage_reorders_a_table_sorted_by_it() {
        let mut m = pod_model(&["a", "b"]);
        let cpu = m.column("CPU").unwrap();
        m.set_usage(Some(&[usage("shop", "a", 10, 0), usage("shop", "b", 20, 0)]));
        m.sort_by(SortKey::Column(cpu));
        assert_eq!(names(&m), vec!["a", "b"]);
        m.set_usage(Some(&[usage("shop", "a", 30, 0), usage("shop", "b", 20, 0)]));
        assert_eq!(names(&m), vec!["b", "a"]);
    }

    #[test]
    fn usage_going_away_resets_a_metric_sort_to_name() {
        let mut m = pod_model(&["b", "a"]);
        m.set_usage(Some(&[usage("shop", "a", 10, 0), usage("shop", "b", 20, 0)]));
        let cpu = m.column("CPU").unwrap();
        m.sort_by(SortKey::Column(cpu));
        m.sort_by(SortKey::Column(cpu));
        assert!(m.sort().desc);
        m.set_usage(None);
        assert_eq!(m.sort(), Sort { key: SortKey::Name, desc: false }, "no invisible sort key");
        assert_eq!(names(&m), vec!["a", "b"]);
        // Another sort key stays.
        let status = m.column("STATUS").unwrap();
        m.sort_by(SortKey::Column(status));
        m.set_usage(Some(&[usage("shop", "a", 10, 0)]));
        m.set_usage(None);
        assert_eq!(m.sort().key, SortKey::Column(status));
    }

    #[test]
    fn the_cursor_stays_on_its_row_when_usage_reorders() {
        let mut m = pod_model(&["a", "b", "c"]);
        let cpu = m.column("CPU").unwrap();
        m.set_usage(Some(&[usage("shop", "a", 10, 0), usage("shop", "b", 20, 0), usage("shop", "c", 30, 0)]));
        m.sort_by(SortKey::Column(cpu));
        m.move_to(1);
        assert_eq!(m.selected().unwrap().name, "b");
        m.set_usage(Some(&[usage("shop", "a", 50, 0), usage("shop", "b", 20, 0), usage("shop", "c", 30, 0)]));
        assert_eq!(names(&m), vec!["b", "c", "a"]);
        assert_eq!(m.selected().unwrap().name, "b", "the key survives the reorder");
        assert_eq!(m.cursor(), 0);
    }

    #[test]
    fn a_nodes_percentages_divide_by_what_it_can_allocate() {
        let kind = crate::model::registry::Registry::builtin().lookup("no").unwrap().clone();
        let mut m = TableModel::new(Arc::new(ColumnSet::for_kind(&kind)));
        let names: Vec<_> = m.columns.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(&names[names.len() - 5..], ["CPU", "MEM", "%CPU", "%MEM", "AGE"]);
        let node = |name: &str, alloc| {
            Arc::new(Row {
                key: name.into(),
                name: name.into(),
                cells: vec![String::new(); m.columns.columns.len()].into(),
                allocatable: alloc,
                ..Row::default()
            })
        };
        let (a, b) = (node("a", Some((4000, 8 << 30))), node("b", None));
        m.set_rows(vec![a.clone(), b.clone()]);
        m.set_usage(Some(&[usage("", "a", 1000, 2 << 30), usage("", "b", 1000, 2 << 30)]));
        assert_eq!(m.metric(&a, ColKind::Cpu), Some(1000));
        assert_eq!(m.metric(&a, ColKind::CpuPct), Some(250), "25.0%");
        assert_eq!(m.metric(&a, ColKind::MemPct), Some(250));
        assert_eq!(m.metric(&b, ColKind::MemPct), None, "no allocatable: no share");
        assert_eq!(m.metric(&b, ColKind::Mem), Some(2 << 30));
    }

    #[test]
    fn marking_toggles_and_moves_down() {
        let mut m = model(vec![row("a", "a", 1), row("a", "b", 1), row("a", "c", 1)]);
        m.toggle_mark();
        assert_eq!(m.cursor(), 1);
        assert_eq!(m.marked_count(), 1);
        m.move_by(-1);
        m.toggle_mark();
        assert_eq!(m.marked_count(), 0, "again unmarks");
        m.move_to_end();
        m.toggle_mark();
        assert_eq!(m.cursor(), 2, "stays on the last row");
        assert_eq!(m.marked_rows().len(), 1);
    }

    #[test]
    fn range_marks_from_the_last_mark_to_the_cursor() {
        let mut m = model((0..6).map(|i| row("a", &format!("p{i}"), 1)).collect());
        m.move_to(1);
        m.toggle_mark();
        m.move_to(4);
        m.mark_range();
        let marked: Vec<_> = m.marked_rows().iter().map(|r| r.name.clone()).collect();
        assert_eq!(marked, vec!["p1", "p2", "p3", "p4"]);
        m.move_to(0);
        m.mark_range();
        assert_eq!(m.marked_count(), 5, "a range upwards from the last end");
        m.clear_marks();
        assert_eq!(m.marked_count(), 0);
        m.move_to(2);
        m.mark_range();
        assert_eq!(m.marked_count(), 1, "no anchor: just the cursor row");
    }

    #[test]
    fn marks_survive_sorting_filtering_and_new_snapshots() {
        let mut m = model(vec![row("a", "web-1", 1), row("a", "web-2", 1), row("a", "db-0", 1)]);
        m.move_to(2);
        m.toggle_mark(); // web-2
        m.move_to(0);
        m.toggle_mark(); // db-0
        m.sort_by(SortKey::Name);
        assert_eq!(m.marked_count(), 2);
        m.set_filter("web");
        assert_eq!(m.marked_count(), 1, "hidden rows are not acted on");
        assert_eq!(m.marked_rows()[0].name, "web-2");
        m.set_filter("");
        assert_eq!(m.marked_count(), 2);
        m.set_rows(vec![row("a", "db-0", 1), row("a", "web-1", 1)]);
        let marked: Vec<_> = m.marked_rows().iter().map(|r| r.name.clone()).collect();
        assert_eq!(marked, vec!["db-0"], "a vanished row is skipped");
        m.set_rows(vec![row("a", "db-0", 1), row("a", "web-1", 1), row("a", "web-2", 1)]);
        assert_eq!(m.marked_count(), 2, "and it is marked again if it returns");
    }

    #[test]
    fn faults_only_keeps_warn_and_error_rows() {
        use crate::model::row::Health::*;
        let mut m = model(vec![
            health_row("a-ok", Ok),
            health_row("b-warn", Warn),
            health_row("c-done", Done),
            health_row("d-err", Error),
        ]);
        m.move_to(3);
        m.set_faults_only(true);
        assert!(m.faults_only());
        assert_eq!(names(&m), vec!["b-warn", "d-err"]);
        assert_eq!(m.total(), 4);
        assert_eq!(m.selected().unwrap().name, "d-err", "selection follows the key");
        m.set_faults_only(false);
        assert_eq!(m.len(), 4);
        assert_eq!(m.selected().unwrap().name, "d-err");
    }

    #[test]
    fn faults_compose_with_the_filter() {
        use crate::model::row::Health::*;
        let mut m = model(vec![health_row("web-ok", Ok), health_row("web-err", Error), health_row("db-err", Error)]);
        m.set_faults_only(true);
        m.set_filter("web");
        assert_eq!(names(&m), vec!["web-err"]);
        m.set_filter("");
        assert_eq!(names(&m), vec!["db-err", "web-err"]);
    }

    #[test]
    fn sorted_by_name_then_namespace_by_default() {
        let m = model(vec![row("b", "web", 1), row("a", "web", 2), row("a", "api", 3)]);
        assert_eq!(names(&m), vec!["api", "web", "web"]);
        assert_eq!(m.row(1).unwrap().namespace, "a");
    }

    #[test]
    fn age_sorts_newest_first_and_toggles() {
        let mut m = model(vec![row("a", "old", 1), row("a", "new", 3), row("a", "mid", 2)]);
        m.sort_by(SortKey::Column(0));
        assert_eq!(names(&m), vec!["new", "mid", "old"]);
        m.sort_by(SortKey::Column(0));
        assert_eq!(names(&m), vec!["old", "mid", "new"]);
    }

    #[test]
    fn selection_follows_the_row_across_updates() {
        let mut m = model(vec![row("a", "b", 1), row("a", "c", 1)]);
        m.move_by(1);
        assert_eq!(m.selected().unwrap().name, "c");
        m.set_rows(vec![row("a", "a", 1), row("a", "b", 1), row("a", "c", 1)]);
        assert_eq!(m.selected().unwrap().name, "c");
        assert_eq!(m.cursor(), 2);
    }

    #[test]
    fn cursor_stays_in_range_when_selected_row_goes() {
        let mut m = model(vec![row("a", "a", 1), row("a", "b", 1), row("a", "c", 1)]);
        m.move_to_end();
        m.set_rows(vec![row("a", "a", 1)]);
        assert_eq!(m.selected().unwrap().name, "a");
        m.set_rows(vec![]);
        assert!(m.selected().is_none());
        m.move_by(1);
    }

    #[test]
    fn scroll_keeps_cursor_visible() {
        let mut m = model((0..100).map(|i| row("a", &format!("p{i:03}"), 1)).collect());
        assert_eq!(m.scroll(10), 0);
        m.move_to(15);
        assert_eq!(m.scroll(10), 6);
        m.move_by(-10);
        assert_eq!(m.scroll(10), 5);
        m.move_to_end();
        assert_eq!(m.scroll(10), 90);
    }

    #[test]
    fn filter_hides_rows_and_keeps_selection() {
        let mut m = model(vec![row("a", "web-1", 1), row("a", "web-2", 1), row("a", "db-0", 1)]);
        m.move_to(2);
        assert_eq!(m.selected().unwrap().name, "web-2");
        m.set_filter("web");
        assert_eq!(names(&m), vec!["web-1", "web-2"]);
        assert_eq!(m.selected().unwrap().name, "web-2");
        assert_eq!(m.total(), 3);
        m.set_filter("");
        assert_eq!(m.len(), 3);
        m.set_filter("zzz");
        assert!(m.is_empty() && m.selected().is_none());
    }

    #[test]
    fn widths_fit_content() {
        let m = model(vec![row("kube-system", "coredns-abc", 1)]);
        assert_eq!(&m.widths()[..2], &["kube-system".len() + 2, "coredns-abc".len() + 2]);
    }

    fn pod(name: &str, status: &str, ready: &str, restarts: &str) -> RowRef {
        Arc::new(Row {
            key: format!("shop/{name}"),
            namespace: "shop".into(),
            name: name.into(),
            cells: vec![ready.into(), status.into(), restarts.into(), String::new(), String::new(), String::new()]
                .into(),
            ..Row::default()
        })
    }

    fn pods_model() -> TableModel {
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        TableModel::new(Arc::new(ColumnSet::for_kind(&kind)))
    }

    #[test]
    fn a_status_change_is_recent_until_it_expires() {
        let t0 = Instant::now();
        let mut m = pods_model();
        m.set_rows(vec![pod("web", "Running", "1/1", "0"), pod("db", "Running", "1/1", "0")]);
        assert!(!m.recent("shop/web", t0), "the first load marks nothing");
        m.apply_rows(vec![pod("web", "Error", "1/1", "0"), pod("db", "Running", "1/1", "0")], t0);
        assert!(m.recent("shop/web", t0));
        assert!(!m.recent("shop/db", t0), "an unchanged row is not recent");
        assert!(m.recent("shop/web", t0 + HIGHLIGHT_FOR - Duration::from_millis(1)));
        assert!(!m.recent("shop/web", t0 + HIGHLIGHT_FOR), "expired");
        m.prune(t0 + HIGHLIGHT_FOR);
        assert!(m.by_key.changed_at.is_empty(), "pruned");
    }

    #[test]
    fn ready_and_restarts_count_other_cells_do_not() {
        let t0 = Instant::now();
        let mut m = pods_model();
        m.set_rows(vec![
            pod("a", "Running", "1/1", "0"),
            pod("b", "Running", "1/1", "0"),
            pod("c", "Running", "1/1", "0"),
        ]);
        let mut c = (*pod("c", "Running", "1/1", "0")).clone();
        c.cells =
            vec!["1/1".into(), "Running".into(), "0".into(), "10.0.0.9".into(), String::new(), String::new()].into();
        m.apply_rows(vec![pod("a", "Running", "0/1", "0"), pod("b", "Running", "1/1", "1"), Arc::new(c)], t0);
        assert!(m.recent("shop/a", t0), "READY");
        assert!(m.recent("shop/b", t0), "RESTARTS");
        assert!(!m.recent("shop/c", t0), "IP is not watched");
    }

    #[test]
    fn a_row_added_after_the_first_load_is_recent() {
        let t0 = Instant::now();
        let mut m = pods_model();
        m.apply_rows(vec![pod("web", "Running", "1/1", "0")], t0);
        assert!(!m.recent("shop/web", t0), "nothing is new before the first load");
        m.apply_rows(vec![pod("web", "Running", "1/1", "0"), pod("new", "Pending", "0/1", "0")], t0);
        assert!(m.recent("shop/new", t0));
        assert!(!m.recent("shop/web", t0));
    }

    #[test]
    fn a_relist_marks_nothing() {
        let t0 = Instant::now();
        let mut m = pods_model();
        m.set_rows(vec![pod("web", "Running", "1/1", "0")]);
        m.set_rows(vec![pod("web", "Error", "0/1", "4"), pod("new", "Pending", "0/1", "0")]);
        assert!(!m.recent("shop/web", t0));
        assert!(!m.recent("shop/new", t0));
    }

    #[test]
    fn a_kind_without_status_columns_marks_only_new_rows() {
        let t0 = Instant::now();
        let mut m = model(vec![row("a", "x", 1)]);
        m.apply_rows(vec![row("a", "x", 2), row("a", "y", 1)], t0);
        assert!(!m.recent("a/x", t0));
        assert!(m.recent("a/y", t0));
    }

    #[test]
    fn numbers_sort_numerically() {
        assert!(number("10") > number("9"));
        assert_eq!(number("3 (5m ago)"), 3);
        assert_eq!(number("<none>"), -1);
    }
}
