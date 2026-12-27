//! Lays a text out for the screen, long lines wrapped under their value: a
//! describe in two columns when it is wide enough, anything else in one.

use std::cell::RefCell;

use crate::{TextKind, TextView};

/// The second column starts from the first of these lines.
const ASIDE: [&str; 2] = ["Conditions:", "Events:"];
/// The least width for two columns: events need room for their message.
const TWO_COLUMNS: usize = 140;
const GAP: usize = 3;

/// One line of a column, or a piece of a wrapped one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// The line it is of.
    pub line: usize,
    pub text: String,
    /// Not the start of its line.
    pub wrapped: bool,
    /// From the conditions, volumes, events and annotations.
    pub aside: bool,
}

/// What is on screen: the second column is empty when there is only one.
#[derive(Debug, Default)]
pub struct Columns {
    pub first: Vec<Piece>,
    pub second: Vec<Piece>,
    /// Where the second column starts.
    pub second_at: usize,
}

impl Columns {
    pub fn rows(&self) -> usize {
        self.first.len().max(self.second.len())
    }
}

/// The rows each line of a text takes at a width: measured once, as every
/// key and frame needs them.
#[derive(Clone, Default)]
pub struct Rows(RefCell<Option<(usize, Vec<usize>)>>);

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rows")
    }
}

impl TextView {
    /// A describe in columns for `width` characters; `None` for any
    /// other text. A search shows the matching lines in one column.
    pub fn columns(&self, width: usize) -> Option<Columns> {
        if self.kind != TextKind::Describe {
            return None;
        }
        let aside = self.lines.iter().position(|l| ASIDE.contains(&l.as_str()))?;
        let wrapped = |lines: &mut dyn Iterator<Item = usize>, width: usize| -> Vec<Piece> {
            let pieces =
                |i: usize| {
                    wrap(&self.lines[i], width).into_iter().enumerate().map(move |(n, text)| {
                        Piece { line: i, text, wrapped: n > 0, aside: i >= aside }
                    })
                };
            lines.flat_map(pieces).collect()
        };
        if let Some(shown) = &self.shown {
            let first = wrapped(&mut shown.iter().copied(), width);
            return Some(Columns { first, ..Columns::default() });
        }
        if width < TWO_COLUMNS {
            let first = wrapped(&mut (0..self.lines.len()), width);
            return Some(Columns { first, ..Columns::default() });
        }
        // Without the blank line between the halves.
        let left = aside.saturating_sub(1);
        let longest = |lines: &[String]| lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        // What the second column doesn't need, the first can have.
        let spare = width.saturating_sub(GAP + longest(&self.lines[aside..]));
        let first_width = longest(&self.lines[..left]).min(spare.max(width * 9 / 20));
        let second_at = first_width + GAP;
        Some(Columns {
            first: wrapped(&mut (0..left), first_width),
            second: wrapped(&mut (aside..self.lines.len()), width - second_at),
            second_at,
        })
    }

    /// How many rows the text takes on a screen `width` characters wide.
    pub(crate) fn row_count(&self, width: usize) -> usize {
        if let Some(columns) = self.columns(width) {
            return columns.rows();
        }
        self.with_rows(width, |rows| self.shown_indices().map(|i| rows[i]).sum())
    }

    /// What is on screen of a text without `columns`: at most `take` rows,
    /// scrolled down `scroll` but not past the end. Only these are laid out.
    pub fn window(&self, scroll: usize, take: usize, width: usize) -> Vec<Piece> {
        self.with_rows(width, |rows| {
            let all: usize = self.shown_indices().map(|i| rows[i]).sum();
            let mut skip = scroll.min(all.saturating_sub(take));
            let mut out = Vec::new();
            for i in self.shown_indices() {
                if out.len() >= take {
                    break;
                }
                if skip >= rows[i] {
                    skip -= rows[i];
                    continue;
                }
                let pieces = wrap(&self.lines[i], width).into_iter().enumerate().skip(skip);
                out.extend(pieces.map(|(n, text)| Piece {
                    line: i,
                    text,
                    wrapped: n > 0,
                    aside: false,
                }));
                skip = 0;
            }
            out.truncate(take);
            out
        })
    }

    fn with_rows<T>(&self, width: usize, f: impl FnOnce(&[usize]) -> T) -> T {
        let mut cache = self.rows.0.borrow_mut();
        if !matches!(&*cache, Some((w, rows)) if *w == width && rows.len() == self.lines.len()) {
            let rows = self.lines.iter().map(|l| wrap(l, width).len()).collect();
            *cache = Some((width, rows));
        }
        f(&cache.as_ref().expect("just measured").1)
    }

    fn shown_indices(&self) -> Box<dyn Iterator<Item = usize> + '_> {
        match &self.shown {
            Some(shown) => Box::new(shown.iter().copied()),
            None => Box::new(0..self.lines.len()),
        }
    }
}

/// `line` in pieces of at most `width`, broken at spaces where there are any,
/// the later ones under the value.
fn wrap(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= width || width == 0 {
        return vec![line.to_string()];
    }
    let indent = value_column(&chars, width * 2 / 3);
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let pad = if at == 0 { 0 } else { indent };
        let room = (width - pad).max(1);
        let mut end = (at + room).min(chars.len());
        if end < chars.len() {
            // Not in the padding before the value.
            let from = if at == 0 { indent } else { at };
            if let Some(space) = (from + 1..=end).rev().find(|&i| chars[i] == ' ') {
                end = space;
            }
        }
        let piece: String = chars[at..end].iter().collect();
        out.push(format!("{}{}", " ".repeat(pad), piece.trim_end()));
        at = end;
        while chars.get(at) == Some(&' ') {
            at += 1;
        }
    }
    out
}

/// Where the last column of `line` starts, looking no further than `most`.
fn value_column(chars: &[char], most: usize) -> usize {
    let mut start = chars.iter().take_while(|c| **c == ' ').count();
    // After a mark: `✗ `, `- `.
    if chars.get(start + 1) == Some(&' ') {
        start += 2;
    }
    (start + 2..=most.min(chars.len() - 1))
        .rev()
        .find(|&i| chars[i] != ' ' && chars[i - 1] == ' ' && chars[i - 2] == ' ')
        .unwrap_or(start.min(most))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Id;

    fn view(lines: &[&str]) -> TextView {
        let mut view = TextView::empty(Id::default(), TextKind::Describe);
        view.lines = lines.iter().map(|l| l.to_string()).collect();
        view
    }

    #[test]
    fn long_lines_wrap_under_their_value() {
        assert_eq!(wrap("Key:  one two three", 14), ["Key:  one two", "      three"]);
        assert_eq!(wrap("Key:  abcdefghijkl", 12), ["Key:  abcdef", "      ghijkl"]);
        assert_eq!(wrap("  Warning  BackOff  a bc de", 30), ["  Warning  BackOff  a bc de"]);
        assert_eq!(
            wrap("  Warning  BackOff  aa bb cc dd ee", 32),
            ["  Warning  BackOff  aa bb cc dd", "                    ee"]
        );
        assert_eq!(wrap("short", 14), ["short"]);
        assert_eq!(wrap("  ✗ one two three", 12), ["  ✗ one two", "    three"]);
        assert_eq!(wrap("  - one two three", 12), ["  - one two", "    three"]);
        assert_eq!(wrap("éééé", 2), ["éé", "éé"]);
    }

    #[test]
    fn two_columns_need_a_wide_screen() {
        let v = view(&["Name:  web", "Status:  Running", "", "Conditions:", "  Ready  True"]);
        let wide = v.columns(140).unwrap();
        assert_eq!((wide.first.len(), wide.second.len(), wide.rows()), (2, 2, 2));
        assert_eq!(wide.second_at, "Status:  Running".len() + GAP);
        assert!(wide.second.iter().all(|p| p.aside));
        let narrow = v.columns(139).unwrap();
        assert_eq!((narrow.rows(), narrow.second.len()), (5, 0));
        assert_eq!(v.row_count(139), 5);
    }

    #[test]
    fn a_short_second_column_leaves_the_first_its_width() {
        let long = "x".repeat(110);
        let v = view(&["Data:", &long, "", "Events:", "  <none>"]);
        assert_eq!(v.columns(140).unwrap().first.len(), 2, "not wrapped at half the width");
    }

    #[test]
    fn a_search_shows_one_column() {
        let mut v = view(&["Name:  web", "", "Conditions:", "  Ready  True"]);
        v.set_filter("ready");
        let c = v.columns(200).unwrap();
        assert_eq!(
            (c.first[0].text.as_str(), c.first[0].aside, c.rows()),
            ("  Ready  True", true, 1)
        );
    }

    #[test]
    fn a_window_starts_inside_a_wrapped_line_and_stops_at_the_end() {
        let mut v = view(&["one two three", "four"]);
        v.kind = TextKind::Yaml;
        let at = |v: &TextView, scroll, take| -> Vec<String> {
            v.window(scroll, take, 5).into_iter().map(|p| p.text).collect()
        };
        assert_eq!(v.row_count(5), 4);
        assert_eq!(at(&v, 1, 2), ["two", "three"]);
        assert_eq!(at(&v, 9, 2), ["three", "four"], "not past the end");
        assert_eq!(v.row_count(20), 2, "measured again at another width");
        // As many lines, but other ones.
        v.replace_lines(vec!["a".into(), "b".into()]);
        assert_eq!(v.row_count(5), 2);
        v.replace_lines(vec!["one two".into(), "b".into()]);
        assert_eq!(v.row_count(5), 3);
        v.set_filter("one");
        assert_eq!((v.row_count(5), at(&v, 0, 9)), (2, vec!["one".into(), "two".into()]));
    }

    #[test]
    fn other_texts_have_no_columns() {
        assert!(view(&["Name:  web", "Status:", "  Conditions:"]).columns(200).is_none());
    }
}
