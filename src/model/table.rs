//! A table's rows with their sorted (and later filtered) order, the
//! selection and the scroll position. The order is recomputed only when rows
//! or sorting change, never per frame. The selection follows the row's key,
//! so live updates don't move the cursor to another object.

use std::collections::HashSet;
use std::sync::Arc;

use super::columns::{ColKind, ColumnSet};
use super::filter::Filter;
use super::row::{Health, RowRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Namespace,
    Name,
    /// Index into the column set.
    Column(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

/// Widest a column grows before its cells are cut.
const MAX_WIDTH: usize = 60;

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
    /// Keys of the marked rows. A key outlives sorting, filtering and new
    /// snapshots; one whose row is gone is simply not counted.
    marks: Box<Marks>,
}

/// Boxed, so a table model (and with it a `View`) stays small.
#[derive(Default)]
struct Marks {
    keys: HashSet<String>,
    /// The row last marked, where a range starts.
    anchor: Option<String>,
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
            marks: Box::default(),
        };
        m.measure();
        m
    }

    pub fn set_rows(&mut self, rows: Vec<RowRef>) {
        self.rows = rows;
        self.loaded = true;
        self.measure();
        self.reorder();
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
        let filter = Filter::new(raw);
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
        if self.marks.keys.remove(&key) {
            self.marks.anchor = None;
        } else {
            self.marks.keys.insert(key.clone());
            self.marks.anchor = Some(key);
        }
        self.move_by(1);
    }

    /// Marks every row from the last marked one to the cursor, both
    /// included (just the cursor row when nothing was marked or the anchor
    /// is hidden), in the order shown.
    pub fn mark_range(&mut self) {
        let Some(key) = self.selected().map(|r| r.key.clone()) else { return };
        let from = self
            .marks
            .anchor
            .as_ref()
            .and_then(|a| self.order.iter().position(|&i| &self.rows[i as usize].key == a))
            .unwrap_or(self.cursor);
        let (lo, hi) = (from.min(self.cursor), from.max(self.cursor));
        for &i in &self.order[lo..=hi] {
            self.marks.keys.insert(self.rows[i as usize].key.clone());
        }
        self.marks.anchor = Some(key);
    }

    pub fn clear_marks(&mut self) {
        self.marks.keys.clear();
        self.marks.anchor = None;
    }

    pub fn is_marked(&self, row: &RowRef) -> bool {
        self.marks.keys.contains(&row.key)
    }

    /// The marked rows that are shown, in display order. Marked rows that
    /// are filtered out or gone are left out, so what a bulk action touches
    /// is what the table shows.
    pub fn marked_rows(&self) -> Vec<RowRef> {
        if self.marks.keys.is_empty() {
            return Vec::new();
        }
        self.order
            .iter()
            .map(|&i| &self.rows[i as usize])
            .filter(|r| self.marks.keys.contains(&r.key))
            .cloned()
            .collect()
    }

    pub fn marked_count(&self) -> usize {
        if self.marks.keys.is_empty() {
            return 0;
        }
        self.order.iter().filter(|&&i| self.marks.keys.contains(&self.rows[i as usize].key)).count()
    }

    /// Keeps the marks of a model this one replaces (new columns, same rows).
    pub fn inherit_marks(&mut self, from: &mut TableModel) {
        std::mem::swap(&mut self.marks, &mut from.marks);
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
        for r in &self.rows {
            w[0] = w[0].max(r.namespace.chars().count());
            w[1] = w[1].max(r.name.chars().count());
            for (i, c) in r.cells.iter().enumerate() {
                if let Some(slot) = w.get_mut(i + 2) {
                    *slot = (*slot).max(c.chars().count());
                }
            }
        }
        // +2: room for the sort arrow next to the header.
        self.widths = w.into_iter().map(|x| (x + 2).min(MAX_WIDTH)).collect();
    }

    fn reorder(&mut self) {
        let (rows, cols, sort) = (&self.rows, &self.columns.columns, self.sort);
        self.order.clear();
        let (filter, faults_only) = (&self.filter, self.faults_only);
        self.order.extend((0..rows.len() as u32).filter(|&i| {
            let r = &rows[i as usize];
            (!faults_only || matches!(r.health, Health::Warn | Health::Error))
                && filter.as_ref().is_none_or(|f| f.matches(r))
        }));
        self.order.sort_unstable_by(|&a, &b| {
            let (a, b) = (&rows[a as usize], &rows[b as usize]);
            let primary = match sort.key {
                SortKey::Namespace => a.namespace.cmp(&b.namespace),
                SortKey::Name => a.name.cmp(&b.name),
                SortKey::Column(i) => match cols.get(i).map(|c| c.kind) {
                    // Ascending age: youngest, i.e. most recently created, first.
                    Some(ColKind::Age) => b.time(i).cmp(&a.time(i)),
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

    #[test]
    fn numbers_sort_numerically() {
        assert!(number("10") > number("9"));
        assert_eq!(number("3 (5m ago)"), 3);
        assert_eq!(number("<none>"), -1);
    }
}
