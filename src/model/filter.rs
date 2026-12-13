//! The `/` filter: a case-insensitive regex over a row's namespace, name
//! and cells (a plain substring if it isn't a valid regex); `!` in front
//! keeps the rows that don't match. `-f text` is a fuzzy match instead: the
//! characters in order somewhere in the name. A view may also set one to
//! exact names alone ([`Filter::names`]).

use std::collections::BTreeSet;

use regex::{Regex, RegexBuilder};

use super::columns::{ColKind, Column, split_op};
use super::row::Row;

#[derive(Debug, Clone)]
pub struct Filter {
    pub raw: String,
    inverse: bool,
    how: How,
}

#[derive(Debug, Clone)]
enum How {
    Regex(Regex),
    /// `-f text`: the lowercased characters, to be found in order in a name.
    Fuzzy(Vec<char>),
    /// Exactly these names, and nothing else of a row (set by a view, not
    /// typed): drawn as the regex that would say it.
    Names(BTreeSet<String>),
}

impl Filter {
    /// A filter that keeps the rows named exactly one of `names` (not the
    /// namespace or cells, as a regex would); `None` for none.
    pub fn names(names: impl IntoIterator<Item = String>) -> Option<Self> {
        let names: BTreeSet<String> = names.into_iter().collect();
        let escaped: Vec<String> = names.iter().map(|n| regex::escape(n)).collect();
        let raw = match &escaped[..] {
            [] => return None,
            [one] => format!("^{one}$"),
            _ => format!("^({})$", escaped.join("|")),
        };
        Some(Self { raw, inverse: false, how: How::Names(names) })
    }

    /// `None` for an empty filter (or a lone `!`).
    pub fn new(raw: &str) -> Option<Self> {
        if let Some(text) = raw.strip_prefix("-f ") {
            let needle: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
            if needle.is_empty() {
                return None;
            }
            return Some(Self { raw: raw.to_owned(), inverse: false, how: How::Fuzzy(needle) });
        }
        let (inverse, pattern) = match raw.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        if pattern.is_empty() {
            return None;
        }
        let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).size_limit(1 << 20).build();
        let re = build(pattern).or_else(|_| build(&regex::escape(pattern))).ok()?;
        Some(Self { raw: raw.to_owned(), inverse, how: How::Regex(re) })
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.hit(text) != self.inverse
    }

    /// Whether any of `texts` matches (with `!`, whether none does).
    pub fn is_match_any<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> bool {
        texts.into_iter().any(|t| self.hit(t)) != self.inverse
    }

    /// A fuzzy filter looks at the name alone; a regex at the namespace and
    /// cells too, as `columns` draw them: an operation by its phase, not
    /// the time in the cell. Either also sees a context's alias.
    pub fn matches(&self, row: &Row, columns: &[Column]) -> bool {
        let hit = row.alias.as_deref().is_some_and(|a| self.hit(a))
            || match &self.how {
                How::Fuzzy(_) | How::Names(_) => self.hit(&row.name),
                How::Regex(_) => {
                    self.hit(&row.name)
                        || self.hit(&row.namespace)
                        || row.cells.iter().enumerate().any(|(i, c)| {
                            let c = match columns.get(i).map(|c| c.kind) {
                                Some(ColKind::Op) => split_op(c).map_or(c.as_str(), |(phase, _)| phase),
                                _ => c,
                            };
                            !c.is_empty() && self.hit(c)
                        })
                }
            };
        hit != self.inverse
    }

    fn hit(&self, text: &str) -> bool {
        match &self.how {
            How::Regex(re) => re.is_match(text),
            How::Names(names) => names.contains(text),
            How::Fuzzy(needle) => {
                let mut want = needle.iter();
                let mut next = want.next();
                for c in text.chars().flat_map(char::to_lowercase) {
                    if Some(&c) == next {
                        next = want.next();
                    }
                }
                next.is_none()
            }
        }
    }
}

impl PartialEq for Filter {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Filter {
        fn matches_row(&self, row: &Row) -> bool {
            self.matches(row, &[])
        }
    }

    fn row(ns: &str, name: &str, status: &str) -> Row {
        Row { namespace: ns.into(), name: name.into(), cells: vec![status.into()].into(), ..Row::default() }
    }

    #[test]
    fn regex_case_insensitive_over_all_fields() {
        let f = Filter::new("web|API").unwrap();
        assert!(f.matches_row(&row("shop", "web-1", "Running")));
        assert!(f.matches_row(&row("shop", "api-2", "Running")));
        assert!(!f.matches_row(&row("shop", "db-0", "Running")));
        let f = Filter::new("crashloop").unwrap();
        assert!(f.matches_row(&row("shop", "db-0", "CrashLoopBackOff")), "matches cells");
        assert!(Filter::new("kube-").unwrap().matches_row(&row("kube-system", "x", "")), "matches namespace");
    }

    #[test]
    fn names_match_a_name_exactly_and_nothing_else() {
        let f = Filter::names(["web".to_owned(), "api".to_owned()]).unwrap();
        assert_eq!(f.raw, "^(api|web)$");
        assert!(f.matches_row(&row("shop", "web", "")));
        assert!(f.matches_row(&row("shop", "api", "")));
        assert!(!f.matches_row(&row("web", "db", "")), "not the namespace");
        assert!(!f.matches_row(&row("shop", "db", "web")), "not a cell");
        assert!(!f.matches_row(&row("shop", "web-1", "")));
        assert!(!f.matches_row(&row("shop", "WEB", "")), "exact");
        assert_eq!(Filter::names(["web".to_owned()]).unwrap().raw, "^web$");
        assert!(Filter::names(Vec::<String>::new()).is_none());
    }

    #[test]
    fn inverse() {
        let f = Filter::new("!Running").unwrap();
        assert!(!f.matches_row(&row("a", "web", "Running")));
        assert!(f.matches_row(&row("a", "web", "Pending")));
    }

    #[test]
    fn invalid_regex_is_a_substring() {
        let f = Filter::new("web(").unwrap();
        assert!(f.matches_row(&row("a", "web(1)", "")));
        assert!(!f.matches_row(&row("a", "web-1", "")));
    }

    #[test]
    fn empty_is_no_filter() {
        assert!(Filter::new("").is_none());
        assert!(Filter::new("!").is_none());
    }

    #[test]
    fn fuzzy_matches_subsequences() {
        let f = Filter::new("-f wb1").unwrap();
        assert!(f.matches_row(&row("shop", "web-1", "Running")));
        assert!(!f.matches_row(&row("shop", "db-0", "Running")));
        assert!(!f.matches_row(&row("shop", "x", "wb1")), "names only, not cells");
        assert!(f.is_match("WEB-1 started"), "case-insensitive, for log lines");
        assert_eq!(f.raw, "-f wb1");
        assert!(Filter::new("-f ").is_none());
    }

    #[test]
    fn an_operation_cell_matches_on_its_phase_not_its_time() {
        use crate::model::columns::{ColKind, Column};
        let cols = [Column::new("LAST SYNC", ColKind::Op)];
        let r = row("argocd", "web", "Failed 1796926516");
        assert!(Filter::new("fail").unwrap().matches(&r, &cols));
        assert!(!Filter::new("1796").unwrap().matches(&r, &cols), "the time is drawn as an age");
        assert!(Filter::new("!1796").unwrap().matches(&r, &cols));
        assert!(Filter::new("1796").unwrap().matches(&r, &[]), "a text column matches whole");
    }
}
