//! The `:` line: text editing plus completion of the first word.

use super::command::KEYWORDS;
use crate::model::registry::Registry;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// `:`, with completion.
    #[default]
    Command,
    /// `/`, applied as you type.
    Filter,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub kind: PromptKind,
    pub input: String,
    pub suggestions: Vec<String>,
    pub pick: usize,
    /// A filter prompt: the row filter the view had when it opened.
    pub before: String,
}

impl Prompt {
    pub fn new(registry: &Registry) -> Self {
        let mut p = Self::default();
        p.suggest(registry);
        p
    }

    pub fn filter(initial: &str) -> Self {
        Self { kind: PromptKind::Filter, input: initial.to_owned(), before: initial.to_owned(), ..Self::default() }
    }

    /// What the picked suggestion adds to the input, drawn dimmed after it.
    pub fn ghost(&self) -> &str {
        self.suggestions.get(self.pick).and_then(|s| s.strip_prefix(&self.input)).unwrap_or("")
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

    /// Tab: take the ghost text; with none left, move to the next
    /// suggestion.
    pub fn complete(&mut self) {
        if self.suggestions.is_empty() {
            return;
        }
        if self.ghost().is_empty() {
            self.pick = (self.pick + 1) % self.suggestions.len();
        }
        self.input = self.suggestions[self.pick].clone();
    }

    pub fn cycle(&mut self, forward: bool) {
        let n = self.suggestions.len();
        if n > 0 {
            self.pick = if forward { (self.pick + 1) % n } else { (self.pick + n - 1) % n };
        }
    }

    /// The input with the ghost text accepted, if the input alone isn't a
    /// known name: `:dep⏎` opens deployments.
    pub fn resolved(&self, registry: &Registry) -> String {
        let first = self.input.split_whitespace().next().unwrap_or_default();
        let known = registry.lookup(first).is_some() || registry.is_alias(first) || KEYWORDS.contains(&first);
        if known || self.input.contains(' ') { self.input.clone() } else { format!("{}{}", self.input, self.ghost()) }
    }

    fn suggest(&mut self, registry: &Registry) {
        self.pick = 0;
        self.suggestions.clear();
        if self.kind == PromptKind::Filter || self.input.is_empty() || self.input.contains(char::is_whitespace) {
            return;
        }
        let lower = self.input.to_lowercase();
        self.suggestions.extend(registry.completions(&lower).into_iter().map(str::to_owned));
        for k in KEYWORDS.iter().filter(|k| k.starts_with(&lower)) {
            if !self.suggestions.iter().any(|s| s == k) {
                self.suggestions.push(k.to_string());
            }
        }
        self.suggestions.sort_by_key(|s| (s.len(), s.clone()));
        // Keep the typed case, so the ghost lines up with the input.
        if self.input != lower {
            self.suggestions.retain(|s| s.starts_with(&self.input) || s.starts_with(&lower));
            for s in &mut self.suggestions {
                s.replace_range(..self.input.len(), &self.input);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> (Prompt, Registry) {
        let r = Registry::builtin();
        let mut p = Prompt::new(&r);
        for c in s.chars() {
            p.push(c, &r);
        }
        (p, r)
    }

    #[test]
    fn ghost_shows_the_shortest_completion() {
        let (p, _) = typed("dep");
        assert_eq!(p.ghost(), "loy");
        assert_eq!(p.suggestions, vec!["deploy", "deployment", "deployments"]);
    }

    #[test]
    fn tab_accepts_then_cycles() {
        let (mut p, _) = typed("dep");
        p.complete();
        assert_eq!(p.input, "deploy");
        p.complete();
        assert_eq!(p.input, "deployment");
    }

    #[test]
    fn enter_on_a_prefix_uses_the_ghost() {
        let (p, r) = typed("dep");
        assert_eq!(p.resolved(&r), "deploy");
        let (p, r) = typed("po");
        assert_eq!(p.resolved(&r), "po");
        let (p, r) = typed("po kube-system");
        assert_eq!(p.resolved(&r), "po kube-system");
    }

    #[test]
    fn keywords_complete_too() {
        let (p, _) = typed("ct");
        assert_eq!(p.ghost(), "x");
    }

    #[test]
    fn no_suggestions_for_the_namespace_word_yet() {
        let (p, _) = typed("po ");
        assert!(p.suggestions.is_empty());
        assert_eq!(p.ghost(), "");
    }

    #[test]
    fn editing() {
        let (mut p, r) = typed("po kube");
        p.delete_word(&r);
        assert_eq!(p.input, "po ");
        p.backspace(&r);
        assert_eq!(p.input, "po");
        assert_eq!(p.suggestions[0], "po");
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
    fn uppercase_input_keeps_its_case() {
        let (p, _) = typed("Dep");
        assert_eq!(p.ghost(), "loy");
    }
}
