//! Fitting a table's columns into the width on screen. Columns are hidden
//! from the right (shown with `›`), the last kept column may be cut, and NAME
//! is cut last.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Space between two columns.
pub const GAP: usize = 2;
/// Room kept for the `›` that says columns are hidden.
pub const MARKER_WIDTH: usize = 2;
/// A cut column keeps at least this many cells, else it is hidden.
const MIN_CUT: usize = 8;
const MIN_NAME: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    /// Index into the table's columns.
    pub index: usize,
    pub width: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub columns: Vec<Column>,
    /// Some columns did not fit: draw the `›` marker.
    pub hidden: bool,
    /// Columns are scrolled out of sight on the left: draw `‹`.
    pub skipped: bool,
}

impl Layout {
    /// Cells taken by the columns and the gaps between them.
    pub fn used(&self) -> usize {
        let widths: usize = self.columns.iter().map(|c| c.width).sum();
        widths + GAP * self.columns.len().saturating_sub(1)
    }
}

/// Fits `headers` whose widest cells are `content` into `width` cells.
pub fn fit(headers: &[String], content: &[usize], width: usize) -> Layout {
    fit_from(headers, content, width, 0)
}

/// A header without its sort arrow.
fn bare(header: &str) -> &str {
    header.trim_end_matches(['↑', '↓'])
}

/// Columns NAME and NAMESPACE stay put when the others scroll sideways.
pub fn pinned(header: &str) -> bool {
    let header = bare(header);
    header.eq_ignore_ascii_case("NAME") || header.eq_ignore_ascii_case("NAMESPACE")
}

/// Like `fit`, with the first `skip` unpinned columns scrolled out of sight.
pub fn fit_from(headers: &[String], content: &[usize], width: usize, skip: usize) -> Layout {
    let header = |i: usize| self::width(&headers[i]);
    let mut w: Vec<usize> =
        (0..headers.len()).map(|i| header(i).max(content.get(i).copied().unwrap_or(0))).collect();
    let name = headers.iter().position(|h| bare(h).eq_ignore_ascii_case("NAME")).unwrap_or(0);
    let mut unpinned = 0;
    let mut keep: Vec<usize> = (0..headers.len())
        .filter(|&i| {
            if pinned(&headers[i]) {
                return true;
            }
            unpinned += 1;
            unpinned > skip
        })
        .collect();
    let skipped = skip > 0 && unpinned > 0;
    let mut hidden = false;
    let total = |keep: &[usize], w: &[usize]| {
        keep.iter().map(|&i| w[i]).sum::<usize>() + GAP * keep.len().saturating_sub(1)
    };

    while let Some(&last) = keep.last() {
        let avail = width.saturating_sub(if hidden { MARKER_WIDTH } else { 0 });
        let used = total(&keep, &w);
        if used <= avail {
            break;
        }
        if last != name {
            let others = used - w[last];
            let room = avail.saturating_sub(others);
            if room >= header(last).max(MIN_CUT) {
                w[last] = room;
                break;
            }
            keep.pop();
            hidden = true;
            continue;
        }
        // Only NAME and the columns left of it remain: those shrink to their
        // headers first, then NAME is cut.
        for &i in &keep {
            if i != name {
                w[i] = w[i].min(header(i));
            }
        }
        let used = total(&keep, &w);
        if used <= avail {
            break;
        }
        let room = avail.saturating_sub(used - w[name]);
        if room >= MIN_NAME || keep.len() == 1 {
            w[name] = room;
            break;
        }
        keep.remove(0);
        hidden = true;
    }

    Layout {
        columns: keep.into_iter().map(|index| Column { index, width: w[index] }).collect(),
        hidden,
        skipped,
    }
}

/// Display width of `s` in terminal cells.
pub fn width(s: &str) -> usize {
    s.width()
}

/// `s` cut to `max` cells, ending in `…` when cut.
pub fn cut(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > max - 1 {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn shown(l: &Layout) -> Vec<(usize, usize)> {
        l.columns.iter().map(|c| (c.index, c.width)).collect()
    }

    const POD: &[&str] = &["NAME", "READY", "STATUS", "RESTARTS", "IP", "NODE", "AGE"];

    #[test]
    fn everything_fits_at_its_natural_width() {
        let l = fit(&s(POD), &[21, 5, 16, 8, 11, 12, 3], 120);
        assert_eq!(shown(&l), [(0, 21), (1, 5), (2, 16), (3, 8), (4, 11), (5, 12), (6, 3)]);
        assert!(!l.hidden);
    }

    #[test]
    fn headers_set_a_minimum_width() {
        let l = fit(&s(POD), &[4, 3, 7, 1, 11, 6, 2], 120);
        assert_eq!(l.columns[3].width, "RESTARTS".len());
    }

    #[test]
    fn columns_hide_from_the_right_with_a_marker() {
        // 21+5+16+8+11+12+3 plus gaps of 2 = 88 > 60
        let l = fit(&s(POD), &[21, 5, 16, 8, 11, 12, 3], 60);
        assert_eq!(shown(&l), [(0, 21), (1, 5), (2, 16), (3, 8)]);
        assert!(l.hidden);
        assert!(l.used() + MARKER_WIDTH <= 60, "{}", l.used());
    }

    #[test]
    fn a_long_last_column_is_cut_rather_than_hidden() {
        let cols = s(&["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"]);
        let l = fit(&cols, &[9, 7, 16, 30, 200], 120);
        assert_eq!(l.columns.len(), 5);
        assert_eq!(l.used(), 120);
        assert!(!l.hidden);
    }

    #[test]
    fn name_is_cut_last() {
        let cols = s(&["NAMESPACE", "NAME", "READY"]);
        let l = fit(&cols, &[20, 60, 5], 40);
        assert_eq!(shown(&l), [(0, 9), (1, 27)]);
        assert!(l.hidden);
        let l = fit(&cols, &[20, 60, 5], 12);
        assert!(l.columns.iter().any(|c| c.index == 1), "NAME stays even when tiny");
        assert!(l.used() + MARKER_WIDTH <= 12);
    }

    #[test]
    fn a_sort_arrow_keeps_name_pinned_and_cut_last() {
        let cols = s(&["NAMESPACE", "NAME↑", "READY"]);
        let l = fit(&cols, &[20, 60, 5], 40);
        assert_eq!(l.columns.iter().map(|c| c.index).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(l.columns[1].width, 27, "NAME↑ is the name");
        assert!(pinned("NAME↓"));
    }

    #[test]
    fn scrolling_skips_unpinned_columns_and_keeps_name() {
        let cols = s(&["NAMESPACE", "NAME", "READY", "STATUS", "AGE"]);
        let l = fit_from(&cols, &[4, 8, 5, 10, 3], 120, 2);
        let shown: Vec<usize> = l.columns.iter().map(|c| c.index).collect();
        assert_eq!(shown, [0, 1, 4], "READY and STATUS scrolled away");
        assert!(l.skipped && !l.hidden);
        assert!(!fit(&cols, &[4, 8, 5, 10, 3], 120).skipped);
    }

    #[test]
    fn cells_are_cut_with_an_ellipsis_by_display_width() {
        assert_eq!(cut("checkout-6c4f9b", 8), "checkou…");
        assert_eq!(cut("db-0", 8), "db-0");
        assert_eq!(cut("日本語テキスト", 5), "日本…");
        assert_eq!(cut("abc", 0), "");
    }

    #[test]
    fn width_is_display_width() {
        assert_eq!(width("日本"), 4);
    }
}
