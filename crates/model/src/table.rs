//! A live table: rows keyed by uid, kept sorted and filtered as watch batches
//! arrive. Drawing only reads the window under the viewport, so a frame costs
//! the same for 50 rows or 5,000.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use regex::{Regex, RegexBuilder};

use crate::health::{Classifier, Health};

/// One resource, formatted once when the watch delivers it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub uid: String,
    pub namespace: Option<String>,
    pub name: String,
    pub cells: Vec<String>,
    pub health: Health,
    /// Creation time in Unix seconds; the AGE column is worked out from it
    /// when drawn, so ages stay current without touching every row.
    /// For an event, when it was last seen.
    pub created: Option<i64>,
    /// The controller that owns it, as (kind, name): `ReplicaSet`, `web-5f6d8c`.
    pub owner: Option<(String, String)>,
    /// An event's count, which its table doesn't show.
    pub count: Option<u64>,
    /// The namespace of this cluster an Argo CD app deploys into.
    pub deploys_to: Option<String>,
    /// Cells joined by tabs, matched by the `/` filter.
    haystack: String,
}

impl Row {
    pub fn new(
        uid: impl Into<String>,
        namespace: Option<String>,
        name: impl Into<String>,
        cells: Vec<String>,
    ) -> Self {
        Row {
            uid: uid.into(),
            namespace,
            name: name.into(),
            haystack: cells.join("\t"),
            cells,
            health: Health::Ok,
            created: None,
            owner: None,
            count: None,
            deploys_to: None,
        }
    }

    pub fn with_created(mut self, created: Option<i64>) -> Self {
        self.created = created;
        self
    }

    pub fn with_count(mut self, count: Option<u64>) -> Self {
        self.count = count;
        self
    }

    pub fn with_deploys_to(mut self, namespace: Option<String>) -> Self {
        self.deploys_to = namespace;
        self
    }

    /// Seconds since `created` as of `now`; without either, what the cell
    /// in `column` said when it was sent.
    pub fn age(&self, now: i64, column: usize) -> Option<f64> {
        match self.created {
            Some(created) if now > 0 => Some((now - created).max(0) as f64),
            _ => self.cells.get(column).and_then(|c| age_seconds(c)),
        }
    }

    pub fn with_owner(mut self, owner: Option<(String, String)>) -> Self {
        self.owner = owner;
        self
    }
}

/// The widest age `format_age` gives below eight years (`5m30s`).
const AGE_WIDTH: usize = 5;

/// Columns drawn from a row's time rather than from its cell.
const AGE_COLUMNS: [&str; 4] = ["AGE", "DEPLOYED", "LAST SEEN", "SEEN"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Table {
    columns: Vec<String>,
    classifier: Classifier,
    age_column: Option<usize>,
    rows: HashMap<String, Row>,
    /// Uids that pass the filters, in sort order.
    order: Vec<String>,
    filter: Option<Filter>,
    filter_text: String,
    faults_only: bool,
    sort: Option<Sort>,
    cursor: usize,
    offset: usize,
    viewport: usize,
    marks: HashSet<String>,
    /// Rows per health, over all rows: [ok, warn, error, done].
    health_counts: [usize; 4],
    /// Widest cell per column among the filtered rows.
    widths: Vec<usize>,
    /// Unpinned columns scrolled out of sight on the left.
    col_offset: usize,
    /// Where a `ctrl-space` range starts.
    last_mark: Option<String>,
}

impl Table {
    pub fn new(columns: Vec<String>) -> Self {
        let mut table = Table {
            classifier: Classifier::new(&columns),
            age_column: columns
                .iter()
                .position(|c| AGE_COLUMNS.iter().any(|a| c.eq_ignore_ascii_case(a))),
            columns,
            ..Table::default()
        };
        table.sort = table.default_sort();
        table
    }

    /// Replaces the columns (the server may send new ones); rows are dropped.
    pub fn set_columns(&mut self, columns: Vec<String>) {
        if columns != self.columns {
            *self = Table {
                viewport: self.viewport,
                filter: self.filter.take(),
                filter_text: std::mem::take(&mut self.filter_text),
                faults_only: self.faults_only,
                ..Table::new(columns)
            };
        }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Appends columns the server does not send (CPU, MEM), keeping the
    /// rows; their cells start empty.
    pub fn add_columns(&mut self, names: &[&str]) {
        let new: Vec<String> = names
            .iter()
            .filter(|n| !self.columns.iter().any(|c| c == *n))
            .map(|n| n.to_string())
            .collect();
        if new.is_empty() {
            return;
        }
        self.columns.extend(new);
        let width = self.columns.len();
        for row in self.rows.values_mut() {
            row.cells.resize(width, String::new());
        }
        self.refresh();
    }

    /// Every row, in no order.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.values()
    }

    /// The AGE column, drawn from each row's creation time.
    pub fn age_column(&self) -> Option<usize> {
        self.age_column
    }

    /// Widest cell per column among the rows that pass the filters, worked
    /// out once per batch for the column fitting.
    pub fn widths(&self) -> &[usize] {
        &self.widths
    }

    /// Applies one watch batch, then re-sorts and re-filters once.
    pub fn apply(&mut self, upserts: Vec<Row>, deletes: &[String]) {
        for uid in deletes {
            self.rows.remove(uid);
            self.marks.remove(uid);
        }
        for mut row in upserts {
            // A fault set by whoever made the row stands.
            if !row.health.is_fault() {
                row.health = self.classifier.classify(&row.cells);
            }
            self.rows.insert(row.uid.clone(), row);
        }
        self.refresh();
    }

    /// Drops every row, e.g. before a fresh list after a watch restart.
    pub fn clear(&mut self) {
        self.rows.clear();
        self.marks.clear();
        self.refresh();
    }

    pub fn total(&self) -> usize {
        self.rows.len()
    }

    /// Rows passing the filters.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// `/` filter: a case-insensitive regex over all cells; an invalid regex
    /// is matched literally; `^web$` matches a whole name. Empty clears it.
    /// `/!x` hides the rows that match; `/-f text` matches names fuzzily (the
    /// letters in order).
    pub fn set_filter(&mut self, text: &str) {
        self.filter_text = text.to_string();
        self.filter = Filter::parse(text);
        self.refresh();
    }

    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }

    /// Unpinned columns scrolled away on the left (`←` `→`).
    pub fn col_offset(&self) -> usize {
        self.col_offset
    }

    /// Scrolls the unpinned columns, keeping at least one in sight.
    pub fn scroll_columns(&mut self, delta: isize) {
        let unpinned = self.columns.iter().filter(|c| !crate::columns::pinned(c)).count();
        let max = unpinned.saturating_sub(1) as isize;
        self.col_offset = (self.col_offset as isize + delta).clamp(0, max) as usize;
    }

    /// Rows per health over the whole table, counted once per batch:
    /// [ok, warn, error, done].
    pub fn health_counts(&self) -> [usize; 4] {
        self.health_counts
    }

    /// How many of all rows are faults.
    pub fn faults(&self) -> usize {
        self.health_counts[1] + self.health_counts[2]
    }

    pub fn set_faults_only(&mut self, on: bool) {
        self.faults_only = on;
        self.refresh();
    }

    pub fn faults_only(&self) -> bool {
        self.faults_only
    }

    /// Sorts by `column`; sorting by the current column again flips direction.
    pub fn sort_by(&mut self, column: usize) {
        if column >= self.columns.len() {
            return;
        }
        self.sort = Some(match self.sort {
            Some(s) if s.column == column => Sort { column, descending: !s.descending },
            _ => Sort { column, descending: false },
        });
        self.refresh();
    }

    pub fn sort(&self) -> Option<Sort> {
        self.sort
    }

    /// By NAME, or newest first for events (LAST SEEN).
    fn default_sort(&self) -> Option<Sort> {
        let find = |name: &str| self.columns.iter().position(|c| c.eq_ignore_ascii_case(name));
        let column = find("NAME").or_else(|| find("LAST SEEN"))?;
        Some(Sort { column, descending: false })
    }

    /// The number of body rows on screen; set by the app on resize.
    pub fn set_viewport(&mut self, rows: usize) {
        self.viewport = rows;
        self.scroll_to_cursor();
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn selected(&self) -> Option<&Row> {
        self.order.get(self.cursor).and_then(|uid| self.rows.get(uid))
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.order.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, last.max(0)) as usize;
        self.scroll_to_cursor();
    }

    pub fn page(&mut self, pages: isize) {
        self.move_by(pages * self.viewport.max(1) as isize);
    }

    pub fn top(&mut self) {
        self.cursor = 0;
        self.scroll_to_cursor();
    }

    pub fn bottom(&mut self) {
        self.cursor = self.order.len().saturating_sub(1);
        self.scroll_to_cursor();
    }

    /// The rows in the window, in order. O(viewport), whatever the total.
    pub fn visible(&self) -> impl Iterator<Item = &Row> {
        let end = (self.offset + self.viewport).min(self.order.len());
        let start = self.offset.min(end);
        self.order[start..end].iter().filter_map(|uid| self.rows.get(uid))
    }

    pub fn toggle_mark(&mut self) {
        if let Some(uid) = self.order.get(self.cursor) {
            if !self.marks.remove(uid) {
                self.marks.insert(uid.clone());
            }
            self.last_mark = Some(uid.clone());
        }
    }

    /// Marks every row from the last one marked (or toggled) to the cursor;
    /// with no mark yet, just the cursor's.
    pub fn mark_range(&mut self) {
        let from = self.last_mark.as_ref().and_then(|uid| self.order.iter().position(|u| u == uid));
        let (a, b) = match from {
            Some(from) => (from.min(self.cursor), from.max(self.cursor)),
            None => (self.cursor, self.cursor),
        };
        for uid in self.order.iter().take(b + 1).skip(a) {
            self.marks.insert(uid.clone());
        }
        self.last_mark = self.order.get(self.cursor).cloned();
    }

    pub fn is_marked(&self, uid: &str) -> bool {
        self.marks.contains(uid)
    }

    pub fn marked(&self) -> impl Iterator<Item = &Row> {
        self.order
            .iter()
            .filter(|uid| self.marks.contains(*uid))
            .filter_map(|uid| self.rows.get(uid))
    }

    /// Puts the cursor on the row with `uid`, if it passes the filters.
    pub fn select(&mut self, uid: &str) {
        if let Some(i) = self.order.iter().position(|u| u == uid) {
            self.cursor = i;
            self.scroll_to_cursor();
        }
    }

    pub fn clear_marks(&mut self) {
        self.marks.clear();
    }

    /// Rebuilds the order after a change, keeping the cursor on the same row
    /// when it is still there.
    fn refresh(&mut self) {
        let selected = self.order.get(self.cursor).cloned();
        let mut counts = [0; 4];
        for row in self.rows.values() {
            counts[health_index(row.health)] += 1;
        }
        self.health_counts = counts;
        let mut order: Vec<&Row> = self
            .rows
            .values()
            .filter(|r| !self.faults_only || r.health.is_fault())
            .filter(|r| self.filter.as_ref().is_none_or(|f| f.keeps(r)))
            .collect();
        let (sort, age) = (self.sort, self.age_column);
        order.sort_by(|a, b| compare(a, b, sort, age));
        let mut widths = vec![0; self.columns.len()];
        for row in &order {
            for (w, cell) in widths.iter_mut().zip(&row.cells) {
                *w = (*w).max(crate::columns::width(cell));
            }
        }
        // Ages are drawn from the clock and can outgrow the printed cells.
        if let Some(w) = self.age_column.and_then(|i| widths.get_mut(i)) {
            *w = (*w).max(AGE_WIDTH);
        }
        self.widths = widths;
        self.order = order.into_iter().map(|r| r.uid.clone()).collect();
        if let Some(uid) = selected
            && let Some(i) = self.order.iter().position(|u| *u == uid)
        {
            self.cursor = i;
        }
        self.cursor = self.cursor.min(self.order.len().saturating_sub(1));
        self.scroll_to_cursor();
    }

    fn scroll_to_cursor(&mut self) {
        let h = self.viewport.max(1);
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + h {
            self.offset = self.cursor + 1 - h;
        }
        let max_offset = self.order.len().saturating_sub(h);
        self.offset = self.offset.min(max_offset);
    }
}

/// The `/` filter.
#[derive(Debug, Clone)]
enum Filter {
    Regex(Regex),
    /// Rows that do not match.
    Not(Regex),
    /// Names with these letters in order, ignoring case.
    Fuzzy(Vec<char>),
}

impl Filter {
    fn parse(text: &str) -> Option<Filter> {
        if text.is_empty() {
            return None;
        }
        let regex = |p: &str| {
            let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).build();
            build(p).or_else(|_| build(&regex::escape(p))).expect("escaped regex")
        };
        if let Some(letters) = text.strip_prefix("-f ") {
            let letters: Vec<char> =
                letters.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
            return (!letters.is_empty()).then_some(Filter::Fuzzy(letters));
        }
        match text.strip_prefix('!') {
            Some("") => None,
            Some(rest) => Some(Filter::Not(regex(rest))),
            None => Some(Filter::Regex(regex(text))),
        }
    }

    fn keeps(&self, row: &Row) -> bool {
        match self {
            Filter::Regex(r) => r.is_match(&row.haystack) || r.is_match(&row.name),
            Filter::Not(r) => !r.is_match(&row.haystack) && !r.is_match(&row.name),
            Filter::Fuzzy(letters) => {
                let mut name = row.name.chars().flat_map(char::to_lowercase);
                letters.iter().all(|l| name.any(|c| c == *l))
            }
        }
    }
}

fn health_index(health: Health) -> usize {
    match health {
        Health::Ok => 0,
        Health::Warn => 1,
        Health::Error => 2,
        Health::Done => 3,
    }
}

fn compare(a: &Row, b: &Row, sort: Option<Sort>, age: Option<usize>) -> Ordering {
    let by_column = sort.map_or(Ordering::Equal, |s| {
        let o = match (a.created, b.created) {
            // Younger first: a later creation time is a smaller age.
            (Some(x), Some(y)) if age == Some(s.column) => y.cmp(&x),
            _ => {
                let x = a.cells.get(s.column).map_or("", String::as_str);
                let y = b.cells.get(s.column).map_or("", String::as_str);
                compare_cells(x, y)
            }
        };
        if s.descending { o.reverse() } else { o }
    });
    by_column
        .then_with(|| a.namespace.cmp(&b.namespace))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.uid.cmp(&b.uid))
}

/// Numbers, `x/y` fractions and ages (`3h`, `2d4h`) compare by value; other
/// cells as text.
fn compare_cells(x: &str, y: &str) -> Ordering {
    match (cell_value(x), cell_value(y)) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => x.cmp(y),
    }
}

fn cell_value(s: &str) -> Option<f64> {
    let s = s.trim();
    // Memory amounts: `128Mi`, `2Gi`.
    for (suffix, scale) in
        [("Ki", 1024.0), ("Mi", 1048576.0), ("Gi", 1073741824.0), ("Ti", 1099511627776.0)]
    {
        if let Some(n) = s.strip_suffix(suffix).and_then(|n| n.parse::<f64>().ok()) {
            return Some(n * scale);
        }
    }
    // "27 (3m ago)" restarts
    let s = s.split_once(' ').map_or(s, |(head, _)| head);
    if let Ok(n) = s.parse::<f64>() {
        return Some(n);
    }
    if let Some((a, b)) = s.split_once('/') {
        let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
        return Some(a + b / 1e6);
    }
    age_seconds(s)
}

/// An age the way kubectl prints it: `45s`, `5m30s`, `65m`, `3h20m`, `30h`,
/// `2d4h`, `40d`, `2y10d`.
pub fn format_age(seconds: i64) -> String {
    let s = seconds.max(0);
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    let with = |big: i64, unit: &str, small: i64, small_unit: &str| {
        if small == 0 { format!("{big}{unit}") } else { format!("{big}{unit}{small}{small_unit}") }
    };
    match s {
        _ if s < 120 => format!("{s}s"),
        _ if m < 10 => with(m, "m", s % 60, "s"),
        _ if m < 180 => format!("{m}m"),
        _ if h < 8 => with(h, "h", m % 60, "m"),
        _ if h < 48 => format!("{h}h"),
        _ if h < 192 => with(d, "d", h % 24, "h"),
        _ if d < 365 * 2 => format!("{d}d"),
        _ if d < 365 * 8 => with(d / 365, "y", d % 365, "d"),
        _ => format!("{}y", d / 365),
    }
}

/// `45s`, `12m`, `3h20m`, `2d`, `1y20d` to seconds.
pub fn age_seconds(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let mut total = 0.0;
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let unit = match c {
            's' => 1.0,
            'm' => 60.0,
            'h' => 3600.0,
            'd' => 86400.0,
            'y' => 365.0 * 86400.0,
            _ => return None,
        };
        total += num.parse::<f64>().ok()? * unit;
        num.clear();
    }
    num.is_empty().then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<String> {
        ["NAME", "READY", "STATUS", "RESTARTS", "AGE"].map(String::from).to_vec()
    }

    fn pod(name: &str, ready: &str, status: &str, restarts: &str, age: &str) -> Row {
        let cells = [name, ready, status, restarts, age].map(String::from).to_vec();
        Row::new(format!("uid-{name}"), Some("shop".into()), name, cells)
    }

    fn names(t: &Table) -> Vec<String> {
        t.visible().map(|r| r.name.clone()).collect()
    }

    fn table() -> Table {
        let mut t = Table::new(cols());
        t.set_viewport(10);
        t.apply(
            vec![
                pod("web", "1/1", "Running", "0", "3h"),
                pod("cart", "0/1", "CrashLoopBackOff", "27", "2h"),
                pod("db", "2/2", "Running", "0", "5h"),
                pod("pay", "0/1", "Pending", "0", "12m"),
                pod("migrate", "0/1", "Completed", "0", "1h"),
            ],
            &[],
        );
        t
    }

    #[test]
    fn rows_sort_by_name_by_default_and_get_their_health() {
        let t = table();
        assert_eq!(names(&t), ["cart", "db", "migrate", "pay", "web"]);
        assert_eq!(t.selected().unwrap().health, Health::Error);
    }

    #[test]
    fn sorting_by_a_column_again_flips_it() {
        let mut t = table();
        t.sort_by(4);
        assert_eq!(names(&t), ["pay", "migrate", "cart", "web", "db"]);
        t.sort_by(4);
        assert_eq!(names(&t), ["db", "web", "cart", "migrate", "pay"]);
    }

    #[test]
    fn numbers_sort_by_value_not_text() {
        let mut t = table();
        t.apply(vec![pod("api", "1/1", "Running", "3", "1h")], &[]);
        t.sort_by(3);
        let restarts: Vec<_> = t.visible().map(|r| r.cells[3].clone()).collect();
        assert_eq!(restarts, ["0", "0", "0", "0", "3", "27"]);
    }

    #[test]
    fn regex_filter_is_case_insensitive_and_bad_regex_is_literal() {
        let mut t = table();
        t.set_filter("^(web|DB)");
        assert_eq!(names(&t), ["db", "web"]);
        assert_eq!((t.len(), t.total()), (2, 5));
        t.set_filter("crash(");
        assert!(t.is_empty());
        t.set_filter("");
        assert_eq!(t.len(), 5);
    }

    #[test]
    fn inverted_and_fuzzy_filters() {
        let mut t = table();
        t.set_filter("!running");
        assert_eq!(names(&t), ["cart", "migrate", "pay"]);
        t.set_filter("-f mgr");
        assert_eq!(names(&t), ["migrate"], "m, g, r in order");
        t.set_filter("-f ca");
        assert_eq!(names(&t), ["cart"]);
        t.set_filter("!");
        assert_eq!(t.len(), 5, "a bare ! filters nothing");
    }

    #[test]
    fn faults_only_keeps_warn_and_error() {
        let mut t = table();
        t.set_faults_only(true);
        assert_eq!(names(&t), ["cart", "pay"]);
    }

    #[test]
    fn cursor_stays_on_its_row_through_updates() {
        let mut t = table();
        t.move_by(3);
        assert_eq!(t.selected().unwrap().name, "pay");
        t.apply(vec![pod("api", "1/1", "Running", "0", "1m")], &["uid-db".into()]);
        assert_eq!(t.selected().unwrap().name, "pay");
    }

    #[test]
    fn cursor_clamps_when_its_row_goes() {
        let mut t = table();
        t.bottom();
        t.apply(vec![], &["uid-web".into()]);
        assert_eq!(t.selected().unwrap().name, "pay");
        t.clear();
        assert!(t.selected().is_none());
        t.move_by(1);
        assert_eq!(t.cursor(), 0);
    }

    #[test]
    fn the_window_follows_the_cursor() {
        let mut t = Table::new(cols());
        t.set_viewport(3);
        t.apply((0..10).map(|i| pod(&format!("p{i}"), "1/1", "Running", "0", "1h")).collect(), &[]);
        t.move_by(4);
        assert_eq!((t.cursor(), t.offset()), (4, 2));
        assert_eq!(names(&t), ["p2", "p3", "p4"]);
        t.move_by(-1);
        assert_eq!(t.offset(), 2, "moving up inside the window does not scroll");
        t.page(1);
        assert_eq!((t.cursor(), t.offset()), (6, 4));
        t.bottom();
        assert_eq!(names(&t), ["p7", "p8", "p9"]);
        t.top();
        assert_eq!(names(&t), ["p0", "p1", "p2"]);
    }

    #[test]
    fn visible_yields_only_the_window_of_a_large_table() {
        let mut t = Table::new(cols());
        t.set_viewport(20);
        t.apply(
            (0..5000).map(|i| pod(&format!("p{i:04}"), "1/1", "Running", "0", "1h")).collect(),
            &[],
        );
        assert_eq!(t.visible().count(), 20);
        t.bottom();
        assert_eq!(t.visible().last().unwrap().name, "p4999");
    }

    #[test]
    fn marks_survive_resorting_and_drop_with_their_row() {
        let mut t = table();
        t.toggle_mark();
        t.move_by(1);
        t.toggle_mark();
        t.sort_by(4);
        let marked: Vec<_> = t.marked().map(|r| r.name.clone()).collect();
        assert_eq!(marked, ["cart", "db"]);
        t.apply(vec![], &["uid-cart".into()]);
        assert!(!t.is_marked("uid-cart") && t.is_marked("uid-db"));
    }

    #[test]
    fn widths_follow_the_filtered_rows() {
        let mut t = table();
        assert_eq!(t.widths(), [7, 3, 16, 2, 5]);
        t.set_filter("^web");
        assert_eq!(t.widths(), [3, 3, 7, 1, 5]);
    }

    #[test]
    fn ages_format_like_kubectl() {
        let cases = [
            (45, "45s"),
            (119, "119s"),
            (330, "5m30s"),
            (600, "10m"),
            (3900, "65m"),
            (12000, "3h20m"),
            (3600 * 30, "30h"),
            (86400 * 2 + 3600 * 4, "2d4h"),
            (86400 * 40, "40d"),
            (86400 * (365 * 2 + 10), "2y10d"),
            (86400 * 365 * 9, "9y"),
            (-5, "0s"),
        ];
        for (secs, want) in cases {
            assert_eq!(format_age(secs), want, "{secs}");
        }
    }

    #[test]
    fn age_sorts_by_creation_time_not_the_printed_cell() {
        let mut t = Table::new(cols());
        t.set_viewport(10);
        let old = pod("old", "1/1", "Running", "0", "1m").with_created(Some(100));
        let new = pod("new", "1/1", "Running", "0", "9h").with_created(Some(900));
        t.apply(vec![old, new], &[]);
        assert_eq!(t.age_column(), Some(4));
        t.sort_by(4);
        assert_eq!(names(&t), ["new", "old"], "youngest first");
    }

    #[test]
    fn events_sort_newest_first() {
        let cols = ["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"].map(String::from).to_vec();
        let mut t = Table::new(cols);
        t.set_viewport(5);
        let ev = |uid: &str, seen: &str| {
            let cells = [seen, "Normal", "Pulled", "pod/a", "m"].map(String::from).to_vec();
            Row::new(uid, Some("shop".into()), uid, cells)
        };
        t.apply(vec![ev("a", "2h"), ev("b", "30s"), ev("c", "5m")], &[]);
        assert_eq!(names(&t), ["b", "c", "a"]);
    }

    #[test]
    fn health_counts_cover_every_row() {
        let mut t = table();
        t.set_filter("web");
        assert_eq!(
            t.health_counts(),
            [2, 1, 1, 1],
            "ok web db, pending pay, crashing cart, done migrate"
        );
    }

    #[test]
    fn an_anchored_filter_matches_the_whole_name() {
        let mut t = table();
        t.set_filter("^web$");
        assert_eq!(names(&t), ["web"]);
        t.set_filter("^(web|db)$");
        assert_eq!(names(&t), ["db", "web"]);
        t.set_filter("^we$");
        assert!(t.is_empty());
    }

    #[test]
    fn an_event_goes_on_ageing_after_it_was_sent() {
        let row = Row::new("e", None, "e", vec!["30s".into()]);
        assert_eq!(row.age(1000, 0), Some(30.0), "no time: what the cell says");
        let row = row.with_created(Some(400));
        assert_eq!((row.age(1000, 0), row.age(0, 0)), (Some(600.0), Some(30.0)));
    }

    #[test]
    fn ranges_mark_from_the_last_mark_to_the_cursor() {
        let mut t = table();
        t.move_by(1);
        t.toggle_mark(); // db
        t.move_by(2);
        t.mark_range(); // db..pay
        let marked: Vec<_> = t.marked().map(|r| r.name.clone()).collect();
        assert_eq!(marked, ["db", "migrate", "pay"]);
        t.clear_marks();
        t.mark_range();
        assert_eq!(t.marked().count(), 1, "the range now starts at the cursor itself");
    }

    #[test]
    fn added_columns_keep_the_rows_and_memory_sorts_by_amount() {
        let mut t = table();
        t.add_columns(&["MEM"]);
        assert_eq!((t.total(), t.columns().len()), (5, 6));
        assert!(t.visible().all(|r| r.cells.len() == 6 && r.cells[5].is_empty()));
        assert_eq!(compare_cells("512Mi", "2Gi"), Ordering::Less);
        assert_eq!(compare_cells("64Mi", "128Mi"), Ordering::Less);
    }

    #[test]
    fn ages_parse() {
        assert_eq!(age_seconds("45s"), Some(45.0));
        assert_eq!(age_seconds("3h20m"), Some(12000.0));
        assert_eq!(age_seconds("2d"), Some(172800.0));
        assert_eq!(age_seconds("<none>"), None);
        assert_eq!(age_seconds("12"), None);
    }

    #[test]
    fn new_columns_keep_the_filter_and_drop_rows() {
        let mut t = table();
        t.set_filter("web");
        t.set_columns(["NAME", "AGE"].map(String::from).to_vec());
        assert_eq!((t.total(), t.filter_text()), (0, "web"));
    }
}
