//! The `/` filter: a case-insensitive regex over a row's namespace, name
//! and cells (a plain substring if it isn't a valid regex); `!` in front
//! keeps the rows that don't match.

use regex::{Regex, RegexBuilder};

use super::row::Row;

#[derive(Debug, Clone)]
pub struct Filter {
    pub raw: String,
    inverse: bool,
    re: Regex,
}

impl Filter {
    /// `None` for an empty filter (or a lone `!`).
    pub fn new(raw: &str) -> Option<Self> {
        let (inverse, pattern) = match raw.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        if pattern.is_empty() {
            return None;
        }
        let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).size_limit(1 << 20).build();
        let re = build(pattern).or_else(|_| build(&regex::escape(pattern))).ok()?;
        Some(Self { raw: raw.to_owned(), inverse, re })
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.re.is_match(text) != self.inverse
    }

    pub fn matches(&self, row: &Row) -> bool {
        let hit = self.re.is_match(&row.name)
            || self.re.is_match(&row.namespace)
            || row.cells.iter().any(|c| !c.is_empty() && self.re.is_match(c));
        hit != self.inverse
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

    fn row(ns: &str, name: &str, status: &str) -> Row {
        Row { namespace: ns.into(), name: name.into(), cells: vec![status.into()].into(), ..Row::default() }
    }

    #[test]
    fn regex_case_insensitive_over_all_fields() {
        let f = Filter::new("web|API").unwrap();
        assert!(f.matches(&row("shop", "web-1", "Running")));
        assert!(f.matches(&row("shop", "api-2", "Running")));
        assert!(!f.matches(&row("shop", "db-0", "Running")));
        let f = Filter::new("crashloop").unwrap();
        assert!(f.matches(&row("shop", "db-0", "CrashLoopBackOff")), "matches cells");
        assert!(Filter::new("kube-").unwrap().matches(&row("kube-system", "x", "")), "matches namespace");
    }

    #[test]
    fn inverse() {
        let f = Filter::new("!Running").unwrap();
        assert!(!f.matches(&row("a", "web", "Running")));
        assert!(f.matches(&row("a", "web", "Pending")));
    }

    #[test]
    fn invalid_regex_is_a_substring() {
        let f = Filter::new("web(").unwrap();
        assert!(f.matches(&row("a", "web(1)", "")));
        assert!(!f.matches(&row("a", "web-1", "")));
    }

    #[test]
    fn empty_is_no_filter() {
        assert!(Filter::new("").is_none());
        assert!(Filter::new("!").is_none());
    }
}
