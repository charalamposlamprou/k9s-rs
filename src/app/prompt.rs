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
    Namespace,
    Context,
}

impl Tag {
    pub fn label(self) -> &'static str {
        match self {
            Tag::Kind => "kind",
            Tag::Alias => "alias",
            Tag::Command => "cmd",
            Tag::Recent => "recent",
            Tag::Namespace => "ns",
            Tag::Context => "context",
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

/// What the words after the first can be, as the app knows it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    /// The cluster's namespaces, or (when they can't be listed) the
    /// fallbacks: favourites and the current one.
    pub namespaces: Vec<String>,
    /// The `0`-`9` namespaces, most recently used first.
    pub favorites: Vec<String>,
    /// The kubeconfig's contexts.
    pub contexts: Vec<String>,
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
    /// Namespaces and contexts, for the words after the first.
    args: Args,
    /// Where the word being typed starts in `input`: what a suggestion replaces.
    token_start: usize,
}

/// How `query` matches a name: 0 a prefix, 1 the start of a word in it
/// (after `-`, `.`, `_`, or a capital: `set` in `ReplicaSet`), 2 its
/// letters in order.
pub(super) fn match_class(name: &str, query: &str) -> Option<u8> {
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

/// The name `typed` most likely meant: the shortest that it prefixes or
/// starts a word of.
pub(super) fn closest<'a>(names: &'a [String], typed: &str) -> Option<&'a str> {
    let q = typed.to_lowercase();
    names
        .iter()
        .filter_map(|n| match_class(n, &q).filter(|c| *c <= 1).map(|c| (c, n.len(), n)))
        .min()
        .map(|(_, _, n)| n.as_str())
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
        self.input = format!("{}{}", &self.input[..self.token_start], s.name);
        self.suggest(registry);
    }

    /// New namespaces or contexts: the list follows.
    pub fn set_args(&mut self, args: Args, registry: &Registry) {
        if self.args != args {
            self.args = args;
            self.suggest(registry);
        }
    }

    /// The rest of the top suggestion past what is typed, to draw dim after
    /// the input: the highlighted one, else the first. Only a prefix
    /// completes in place, and an empty first word has no guess.
    pub fn ghost(&self) -> String {
        let Some(s) = self.suggestions.get(self.pick.unwrap_or(0)) else { return String::new() };
        let typed = &self.input[self.token_start..];
        if typed.is_empty() && self.token_start == 0 {
            return String::new();
        }
        let n = typed.chars().count();
        let (mut have, mut want) = (typed.chars().flat_map(char::to_lowercase), s.name.chars());
        let prefix = want.by_ref().take(n).flat_map(char::to_lowercase).eq(have.by_ref());
        if prefix { s.name.chars().skip(n).collect() } else { String::new() }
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
            return format!("{}{}", &self.input[..self.token_start], s.name);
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

    /// The word after the first: a namespace for a resource, a context for
    /// `:ctx`. Nothing after a flag (`-l`, `-f`, or a word starting with
    /// `-`), for a filter or a selector, or once the namespace is given.
    fn suggest_arg(&mut self, registry: &Registry) {
        let start = self.input.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let before: Vec<&str> = self.input[..start].split_whitespace().collect();
        let cur = &self.input[start..];
        let Some((first, given)) = before.split_first() else { return };
        if cur.starts_with(['-', '/']) || cur.contains(['=', '(']) || self.input.contains('(') {
            return;
        }
        let q = cur.to_lowercase();
        // (class, order among the entries that rank first, length, entry)
        let mut found: Vec<(u8, usize, usize, Suggestion)> = Vec::new();
        let first_lower = first.to_lowercase();
        if matches!(first_lower.as_str(), "ctx" | "context" | "contexts") {
            if !given.is_empty() {
                return;
            }
            for (i, c) in self.args.contexts.iter().enumerate() {
                if let Some(class) = match_class(c, &q) {
                    let order = if q.is_empty() { i } else { c.len() };
                    found.push((class, 0, order, Suggestion::new(c, String::new(), Tag::Context)));
                }
            }
        } else {
            // An alias stands for its target, which may name a namespace already.
            let target = registry.expand(first);
            let target_words: Vec<&str> = target.as_deref().map(|t| t.split_whitespace().collect()).unwrap_or_default();
            let (kind_word, from_alias) = match target_words.split_first() {
                Some((k, rest)) => (k.to_lowercase(), rest),
                None => (first_lower.clone(), &[][..]),
            };
            if !matches!(kind_word.as_str(), "pulses" | "pulse") {
                let Some(kind) = registry.lookup(&kind_word) else { return };
                if !kind.namespaced {
                    return;
                }
            }
            // A flag eats the word after it; any other word is a namespace
            // (or a filter or selector) already given.
            let mut words = from_alias.iter().chain(given.iter());
            while let Some(w) = words.next() {
                if matches!(*w, "-l" | "-f") {
                    words.next();
                } else if matches!(*w, "-A" | "*") || !(w.starts_with(['-', '/']) || w.contains('=')) {
                    return;
                }
            }
            if before.last().is_some_and(|w| matches!(*w, "-l" | "-f")) {
                return;
            }
            let top: Vec<String> =
                std::iter::once("all".to_owned()).chain(self.args.favorites.iter().cloned()).collect();
            for (i, n) in top.iter().enumerate() {
                if let Some(class) = match_class(n, &q)
                    && !found.iter().any(|f| f.3.name == *n)
                {
                    let hint = if i == 0 { "every namespace" } else { "" };
                    found.push((class, 0, i, Suggestion::new(n, hint.to_owned(), Tag::Namespace)));
                }
            }
            for n in &self.args.namespaces {
                if let Some(class) = match_class(n, &q)
                    && !found.iter().any(|f| f.3.name == *n)
                {
                    found.push((
                        class,
                        1,
                        if q.is_empty() { 0 } else { n.len() },
                        Suggestion::new(n, String::new(), Tag::Namespace),
                    ));
                }
            }
        }
        found.sort_by(|a, b| (a.0, a.1, a.2, &a.3.name).cmp(&(b.0, b.1, b.2, &b.3.name)));
        self.token_start = start;
        self.suggestions = found.into_iter().map(|f| f.3).take(MAX_SUGGESTIONS).collect();
    }

    fn suggest(&mut self, registry: &Registry) {
        self.pick = None;
        self.suggestions.clear();
        self.token_start = 0;
        if self.kind == PromptKind::Filter {
            return;
        }
        if self.input.is_empty() {
            self.suggestions = self.recent.iter().map(|r| Suggestion::new(r, String::new(), Tag::Recent)).collect();
            return;
        }
        if self.input.contains(char::is_whitespace) {
            self.suggest_arg(registry);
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

    fn typed_args(s: &str) -> (Prompt, Registry) {
        let r = Registry::builtin();
        let mut p = Prompt::new(&r, &[]);
        p.set_args(
            Args {
                namespaces: ["kube-system", "api-gateway", "apps", "default", "shop"].map(String::from).into(),
                favorites: ["shop", "default"].map(String::from).into(),
                contexts: ["prod-eu", "prod-us", "kind-dev", "staging"].map(String::from).into(),
            },
            &r,
        );
        for c in s.chars() {
            p.push(c, &r);
        }
        (p, r)
    }

    #[test]
    fn a_namespace_prefix_lists_the_matching_ones_with_the_rest_as_the_ghost() {
        let (p, _) = typed_args("pods ap");
        assert_eq!(names(&p), ["apps", "api-gateway"]);
        assert!(p.suggestions.iter().all(|s| s.tag == Tag::Namespace));
        assert_eq!(p.ghost(), "ps");
    }

    #[test]
    fn pulses_completes_a_namespace_once() {
        for cmd in ["pulses ", "pulse "] {
            let (p, _) = typed_args(cmd);
            assert_eq!(names(&p)[..3], ["all", "shop", "default"], "{cmd}");
            assert!(p.suggestions.iter().all(|s| s.tag == Tag::Namespace));
        }
        let (p, _) = typed_args("pulses ap");
        assert_eq!(names(&p), ["apps", "api-gateway"]);
        let (p, _) = typed_args("pulses shop ");
        assert!(p.suggestions.is_empty());
    }

    #[test]
    fn tab_completes_the_current_word_only() {
        let (mut p, r) = typed_args("pods ap");
        p.complete(&r);
        assert_eq!(p.input, "pods apps");
        // A highlighted row goes in, and enter runs it after the earlier words.
        let (mut p, r) = typed_args("pods ap");
        p.cycle(true);
        p.cycle(true);
        assert_eq!(p.resolved(&r), "pods api-gateway");
        p.complete(&r);
        assert_eq!(p.input, "pods api-gateway");
    }

    #[test]
    fn an_empty_namespace_word_lists_all_then_favourites_then_the_rest() {
        let (p, _) = typed_args("pods ");
        assert_eq!(names(&p), ["all", "shop", "default", "api-gateway", "apps", "kube-system"]);
        assert_eq!(p.ghost(), "all");
        // A resource's short name and a config alias take a namespace too.
        assert_eq!(names(&typed_args("po ").0)[0], "all");
    }

    #[test]
    fn favourites_and_all_lead_within_a_match_class() {
        let (p, _) = typed_args("pods s");
        // Prefix: the favourite `shop` before `staging`-like others; the word
        // starts and scattered matches after.
        assert_eq!(p.suggestions[0].name, "shop");
        let (p, _) = typed_args("pods al");
        assert_eq!(p.suggestions[0].name, "all");
    }

    #[test]
    fn ctx_completes_contexts() {
        let (p, _) = typed_args("ctx pr");
        assert_eq!(names(&p), ["prod-eu", "prod-us"]);
        assert!(p.suggestions.iter().all(|s| s.tag == Tag::Context));
        assert_eq!(p.ghost(), "od-eu");
        let (mut p, r) = typed_args("ctx pr");
        p.complete(&r);
        assert_eq!(p.input, "ctx prod-eu");
        // Only the one word, and nothing for commands that take none.
        assert!(typed_args("ctx prod-eu ").0.suggestions.is_empty());
        assert!(typed_args("quit ").0.suggestions.is_empty());
        assert!(typed_args("nosuchthing ").0.suggestions.is_empty());
    }

    #[test]
    fn many_contexts_are_capped_at_ten() {
        let r = Registry::builtin();
        let mut p = Prompt::new(&r, &[]);
        let contexts = (0..40).map(|i| format!("cluster-{i}")).collect();
        p.set_args(Args { contexts, ..Args::default() }, &r);
        "ctx ".chars().for_each(|c| p.push(c, &r));
        assert_eq!(p.suggestions.len(), MAX_SUGGESTIONS);
        assert_eq!(p.ghost(), "cluster-0");
    }

    #[test]
    fn nothing_is_suggested_after_a_flag_or_for_a_selector() {
        for line in [
            "pods -l app=we",
            "pods -l ",
            "pods -l a",
            "pods -f ",
            "pods -",
            "pods /ap",
            "pods app=",
            "pods env in (a, b",
            "pods apps ",
            "pods apps ap",
        ] {
            let (p, _) = typed_args(line);
            assert!(p.suggestions.is_empty(), "{line}: {:?}", names(&p));
            assert_eq!(p.ghost(), "", "{line}");
        }
        // A selector first leaves the namespace word open.
        assert_eq!(typed_args("pods -l app=web ap").0.suggestions[0].name, "apps");
        assert_eq!(typed_args("pods /x ap").0.suggestions[0].name, "apps");
    }

    #[test]
    fn a_prefix_of_a_kind_has_its_rest_as_the_ghost() {
        let (p, _) = typed("dep");
        assert_eq!(p.ghost(), "loyments");
        // Not a prefix (a word start), or an empty prompt.
        assert_eq!(typed("set").0.ghost(), "");
        assert_eq!(typed("").0.ghost(), "");
        assert_eq!(typed("DEP").0.ghost(), "loyments");
    }

    #[test]
    fn enter_with_nothing_highlighted_runs_as_typed() {
        let (p, r) = typed_args("pods ap");
        assert_eq!(p.resolved(&r), "pods ap");
        let (p, r) = typed_args("ctx pr");
        assert_eq!(p.resolved(&r), "ctx pr");
    }

    #[test]
    fn new_args_refresh_the_list() {
        let (mut p, r) = typed_args("pods ap");
        p.set_args(Args { namespaces: vec!["apex".into()], ..Args::default() }, &r);
        assert_eq!(names(&p), ["apex"]);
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
