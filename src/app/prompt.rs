//! The `:` line: text editing plus a ranked list of what the first word
//! could be.

use super::command::KEYWORDS;
use crate::model::registry::Registry;

/// Rows the list shows, at most.
pub const MAX_SUGGESTIONS: usize = 10;
/// Recent commands offered while the input is empty.
const MAX_RECENT: usize = 5;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// `:`, with completion.
    #[default]
    Command,
    /// `/`, applied as you type.
    Filter,
}

/// What a suggestion is, drawn dim on the right of its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Kind,
    Alias,
    Command,
    Recent,
}

impl Tag {
    pub fn label(self) -> &'static str {
        match self {
            Tag::Kind => "kind",
            Tag::Alias => "alias",
            Tag::Command => "cmd",
            Tag::Recent => "recent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What tab puts in the input and enter runs.
    pub name: String,
    /// Dim, beside the name: a kind's short names, an alias's target.
    pub hint: String,
    pub tag: Tag,
}

impl Suggestion {
    fn new(name: &str, hint: String, tag: Tag) -> Self {
        Self { name: name.to_owned(), hint, tag }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub kind: PromptKind,
    pub input: String,
    pub suggestions: Vec<Suggestion>,
    /// The highlighted suggestion, once `↑↓` picked one.
    pub pick: Option<usize>,
    /// Earlier command lines, newest first.
    recent: Vec<String>,
    /// A filter prompt: the row filter the view had when it opened.
    pub before: String,
}

/// How `query` matches a name: 0 a prefix, 1 the start of a word in it
/// (after `-`, `.`, `_`, or a capital: `set` in `ReplicaSet`), 2 its
/// letters in order.
fn match_class(name: &str, query: &str) -> Option<u8> {
    let lower = name.to_lowercase();
    if lower.starts_with(query) {
        return Some(0);
    }
    let mut prev: Option<char> = None;
    for (i, c) in name.char_indices() {
        let starts = prev.is_some_and(|p| matches!(p, '-' | '.' | '_') || (p.is_lowercase() && c.is_uppercase()));
        if starts && name[i..].to_lowercase().starts_with(query) {
            return Some(1);
        }
        prev = Some(c);
    }
    if query.chars().count() >= 2 {
        let mut rest = query.chars().peekable();
        for c in lower.chars() {
            if rest.peek() == Some(&c) {
                rest.next();
            }
        }
        if rest.peek().is_none() {
            return Some(2);
        }
    }
    None
}

impl Prompt {
    /// A `:` prompt; `history` is the command lines so far, oldest first.
    pub fn new(registry: &Registry, history: &[String]) -> Self {
        let mut recent: Vec<String> = Vec::new();
        for line in history.iter().rev() {
            if !recent.contains(line) {
                recent.push(line.clone());
            }
            if recent.len() == MAX_RECENT {
                break;
            }
        }
        let mut p = Self { recent, ..Self::default() };
        p.suggest(registry);
        p
    }

    pub fn filter(initial: &str) -> Self {
        Self { kind: PromptKind::Filter, input: initial.to_owned(), before: initial.to_owned(), ..Self::default() }
    }

    pub fn push(&mut self, c: char, registry: &Registry) {
        self.input.push(c);
        self.suggest(registry);
    }

    pub fn backspace(&mut self, registry: &Registry) {
        self.input.pop();
        self.suggest(registry);
    }

    pub fn clear(&mut self, registry: &Registry) {
        self.input.clear();
        self.suggest(registry);
    }

    pub fn delete_word(&mut self, registry: &Registry) {
        let trimmed = self.input.trim_end();
        let cut = trimmed.rfind(' ').map_or(0, |i| i + 1);
        self.input.truncate(cut);
        self.suggest(registry);
    }

    /// Tab: the highlighted suggestion (the first, with none highlighted)
    /// goes into the input.
    pub fn complete(&mut self, registry: &Registry) {
        let Some(s) = self.suggestions.get(self.pick.unwrap_or(0)) else { return };
        self.input = s.name.clone();
        self.suggest(registry);
    }

    pub fn cycle(&mut self, forward: bool) {
        let n = self.suggestions.len();
        if n == 0 {
            return;
        }
        self.pick = Some(match (self.pick, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        });
    }

    /// What enter runs: the highlighted suggestion, else the input. A
    /// prefix of a name stands for the best match (`:dep⏎` opens
    /// deployments) unless it already is a known name.
    pub fn resolved(&self, registry: &Registry) -> String {
        if let Some(s) = self.pick.and_then(|i| self.suggestions.get(i)) {
            return s.name.clone();
        }
        let first = self.input.split_whitespace().next().unwrap_or_default();
        let known = registry.lookup(first).is_some() || registry.is_alias(first) || KEYWORDS.contains(&first);
        // One character is too little to guess from: run it as typed.
        if known || self.input.contains(' ') || self.input.chars().count() == 1 {
            return self.input.clone();
        }
        let lower = self.input.to_lowercase();
        match self.suggestions.first() {
            Some(s)
                if !self.input.is_empty()
                    && (s.name.to_lowercase().starts_with(&lower)
                        || (s.tag == Tag::Kind
                            && s.hint.split(", ").any(|h| h.to_lowercase().starts_with(&lower)))) =>
            {
                s.name.clone()
            }
            _ => self.input.clone(),
        }
    }

    fn suggest(&mut self, registry: &Registry) {
        self.pick = None;
        self.suggestions.clear();
        if self.kind == PromptKind::Filter {
            return;
        }
        if self.input.is_empty() {
            self.suggestions = self.recent.iter().map(|r| Suggestion::new(r, String::new(), Tag::Recent)).collect();
            return;
        }
        if self.input.contains(char::is_whitespace) {
            return;
        }
        let q = self.input.to_lowercase();
        let dotted = q.contains('.');
        // (class, length of the name shown, entry)
        let mut found: Vec<(u8, usize, Suggestion)> = Vec::new();
        for k in registry.kinds() {
            let names = k.names();
            let best = names
                .iter()
                .filter(|n| dotted || !n.contains('.'))
                .chain(std::iter::once(&k.kind))
                .filter_map(|n| match_class(n, &q).map(|c| (c, n.len())))
                .min();
            let Some((class, _)) = best else { continue };
            let name = if registry.lookup(&k.plural) == Some(k) { k.plural.clone() } else { k.full_name() };
            let mut hint: Vec<&str> = Vec::new();
            for n in &names {
                let own = n == &k.plural || n == &k.singular || n.eq_ignore_ascii_case(&k.kind) || n.contains('.');
                if !own && !hint.contains(&n.as_str()) {
                    hint.push(n);
                }
            }
            found.push((class, name.len(), Suggestion::new(&name, hint.join(", "), Tag::Kind)));
        }
        for (alias, line) in registry.user_aliases() {
            if let Some(class) = match_class(alias, &q) {
                found.push((class, alias.len(), Suggestion::new(alias, line.to_owned(), Tag::Alias)));
            }
        }
        for k in KEYWORDS {
            if let Some(class) = match_class(k, &q) {
                found.push((class, k.len(), Suggestion::new(k, String::new(), Tag::Command)));
            }
        }
        found.sort_by(|a, b| (a.0, a.1, &a.2.name).cmp(&(b.0, b.1, &b.2.name)));
        found.dedup_by(|a, b| a.2.name == b.2.name);
        self.suggestions = found.into_iter().map(|f| f.2).take(MAX_SUGGESTIONS).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> (Prompt, Registry) {
        let r = Registry::builtin();
        let mut p = Prompt::new(&r, &[]);
        for c in s.chars() {
            p.push(c, &r);
        }
        (p, r)
    }

    fn names(p: &Prompt) -> Vec<&str> {
        p.suggestions.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn a_kind_is_listed_once_with_its_short_names_beside_it() {
        let (p, _) = typed("de");
        let d = p.suggestions.iter().find(|s| s.name == "deployments").expect("deployments");
        assert_eq!(d.tag, Tag::Kind);
        assert!(d.hint.split(", ").any(|h| h == "deploy"), "{}", d.hint);
        assert_eq!(names(&p).iter().filter(|n| **n == "deployments").count(), 1);
    }

    #[test]
    fn prefix_matches_come_before_word_starts_before_subsequences() {
        // `set` starts a word in `ReplicaSet`, and is only scattered in `secrets`.
        let (p, _) = typed("set");
        let n = names(&p);
        let at = |name: &str| n.iter().position(|x| *x == name).unwrap_or_else(|| panic!("{name} in {n:?}"));
        assert!(at("replicasets") < at("secrets"), "{n:?}");
        assert!(at("statefulsets") < at("persistentvolumes"), "{n:?}");
        // A prefix beats both: `sec` over `statefulsets`'s scattered letters.
        let (p, _) = typed("sec");
        assert_eq!(p.suggestions[0].name, "secrets");
        let (p, _) = typed("rs");
        assert_eq!(p.suggestions[0].name, "replicasets", "{:?}", names(&p));
        let (p, _) = typed("dpl");
        assert!(names(&p).contains(&"deployments"), "subsequence: {:?}", names(&p));
    }

    #[test]
    fn prefix_matches_are_shortest_first() {
        let (p, _) = typed("de");
        let lens: Vec<usize> =
            p.suggestions.iter().take_while(|s| s.name.starts_with("de")).map(|s| s.name.len()).collect();
        assert!(!lens.is_empty() && lens.windows(2).all(|w| w[0] <= w[1]), "{:?}", names(&p));
    }

    #[test]
    fn ties_in_a_match_class_break_by_the_displayed_name_length() {
        for q in ["c", "cr", "co", "de", "d", "p", "po", "s", "se", "n", "no", "r", "re", "st", "i", "in"] {
            let (p, _) = typed(q);
            let keys: Vec<(u8, usize)> =
                p.suggestions.iter().map(|s| (match_class(&s.name, q).unwrap_or(9), s.name.len())).collect();
            // Only the names that themselves start with the query: another
            // may be listed by a short name it matched through.
            let by_name: Vec<(u8, usize)> = keys.iter().copied().filter(|k| k.0 == 0).collect();
            assert!(by_name.windows(2).all(|w| w[0] <= w[1]), "{q}: {by_name:?} {:?}", names(&p));
        }
    }

    #[test]
    fn one_typed_character_runs_as_typed_with_nothing_highlighted() {
        // `p` alone is not `pods`: with no highlight enter runs what was typed.
        let (p, r) = typed("p");
        assert_eq!(p.resolved(&r), "p");
        // Two characters still stand for the best match, and a highlight wins.
        let (p, r) = typed("dep");
        assert_eq!(p.resolved(&r), "deployments");
        let (mut p, r) = typed("p");
        p.cycle(true);
        assert_eq!(p.resolved(&r), p.suggestions[0].name);
    }

    #[test]
    fn at_most_ten() {
        let mut kinds = Registry::builtin().kinds().to_vec();
        for i in 0..20 {
            let mut k = kinds[0].clone();
            (k.group, k.kind, k.plural, k.singular, k.short_names) =
                (format!("g{i}.io"), format!("Thing{i}"), format!("things{i}"), format!("thing{i}"), vec![]);
            kinds.push(k);
        }
        let r = Registry::new(kinds);
        let mut p = Prompt::new(&r, &[]);
        p.push('t', &r);
        assert_eq!(p.suggestions.len(), MAX_SUGGESTIONS, "{:?}", names(&p));
    }

    #[test]
    fn commands_are_tagged_cmd() {
        let (p, _) = typed("ct");
        let c = p.suggestions.iter().find(|s| s.name == "ctx").unwrap();
        assert_eq!(c.tag, Tag::Command);
    }

    #[test]
    fn arrows_move_the_highlight_and_wrap() {
        let (mut p, _) = typed("de");
        assert_eq!(p.pick, None);
        p.cycle(true);
        assert_eq!(p.pick, Some(0));
        p.cycle(true);
        assert_eq!(p.pick, Some(1));
        p.cycle(false);
        p.cycle(false);
        assert_eq!(p.pick, Some(p.suggestions.len() - 1));
        let (mut p, _) = typed("de");
        p.cycle(false);
        assert_eq!(p.pick, Some(p.suggestions.len() - 1));
    }

    #[test]
    fn tab_completes_the_highlighted_entry_or_the_first() {
        let (mut p, r) = typed("de");
        let first = p.suggestions[0].name.clone();
        p.complete(&r);
        assert_eq!(p.input, first);
        let (mut p, r) = typed("de");
        p.cycle(true);
        p.cycle(true);
        let second = p.suggestions[1].name.clone();
        p.complete(&r);
        assert_eq!(p.input, second);
    }

    #[test]
    fn enter_runs_the_highlighted_entry_else_the_typed_text() {
        let (mut p, r) = typed("de");
        p.cycle(true);
        p.cycle(true);
        assert_eq!(p.resolved(&r), p.suggestions[1].name);
        let (p, r) = typed("po");
        assert_eq!(p.resolved(&r), "po");
        let (p, r) = typed("po kube-system");
        assert_eq!(p.resolved(&r), "po kube-system");
        let (p, r) = typed("deploy shop");
        assert_eq!(p.resolved(&r), "deploy shop");
        let (p, r) = typed("sv");
        assert_eq!(p.resolved(&r), "services", "a prefix of a short name");
        let (p, r) = typed("dep");
        assert_eq!(p.resolved(&r), "deployments", "a bare prefix still opens its best match");
    }

    #[test]
    fn recent_commands_fill_an_empty_prompt() {
        let r = Registry::builtin();
        let history: Vec<String> = ["pods", "svc shop", "pods", "cm", "deploy", "ing", "sts"].map(String::from).into();
        let mut p = Prompt::new(&r, &history);
        assert_eq!(names(&p), ["sts", "ing", "deploy", "cm", "pods"]);
        assert!(p.suggestions.iter().all(|s| s.tag == Tag::Recent));
        p.push('s', &r);
        assert!(p.suggestions.iter().all(|s| s.tag != Tag::Recent));
        p.backspace(&r);
        assert_eq!(p.suggestions.len(), 5);
        p.cycle(true);
        assert_eq!(p.resolved(&r), "sts");
    }

    #[test]
    fn config_aliases_are_listed_as_aliases() {
        let r = Registry::builtin().with_aliases(&[("webs".to_owned(), "pods shop app=web".to_owned())]);
        let mut p = Prompt::new(&r, &[]);
        for c in "we".chars() {
            p.push(c, &r);
        }
        let a = p.suggestions.iter().find(|s| s.name == "webs").expect("alias listed");
        assert_eq!((a.tag, a.hint.as_str()), (Tag::Alias, "pods shop app=web"));
    }

    #[test]
    fn no_suggestions_for_the_namespace_word_yet() {
        let (p, _) = typed("po ");
        assert!(p.suggestions.is_empty());
    }

    #[test]
    fn editing() {
        let (mut p, r) = typed("po kube");
        p.delete_word(&r);
        assert_eq!(p.input, "po ");
        p.backspace(&r);
        assert_eq!(p.input, "po");
        assert_eq!(p.suggestions[0].name, "pods");
        p.clear(&r);
        assert!(p.input.is_empty() && p.suggestions.is_empty());
    }

    #[test]
    fn filters_never_suggest() {
        let r = Registry::builtin();
        let mut p = Prompt::filter("");
        p.push('p', &r);
        assert!(p.suggestions.is_empty());
        assert_eq!(p.input, "p");
    }

    #[test]
    fn uppercase_input_matches_too() {
        let (p, _) = typed("Dep");
        assert!(names(&p).contains(&"deployments"));
    }
}
