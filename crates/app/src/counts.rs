//! How many objects there are of each kind the `:` prompt suggests: from an
//! open table when there is one, else asked of the server, a second after
//! the typing at most, and kept for a while.

use std::collections::HashMap;

use model::kinds::KindInfo;

use crate::{App, Effect, Id, PromptMode, Source, View};

/// Seconds a count is good for.
const KEEP_TICKS: u64 = 30;
/// How many suggestions are asked about: what the list shows.
const ASKED: usize = 8;

type Key = (String, Option<String>);

#[derive(Debug, Default)]
pub(crate) struct Counts {
    /// By qualified name and namespace: the count and when it was asked.
    known: HashMap<Key, (Option<usize>, u64)>,
    /// Answers to anything asked before the last switch are dropped.
    since: Id,
}

impl Counts {
    /// Forgets everything: another cluster has other counts.
    pub(crate) fn clear(&mut self, next: Id) {
        self.known.clear();
        self.since = next;
    }

    pub(crate) fn answer(
        &mut self,
        id: Id,
        namespace: Option<String>,
        counts: Vec<(String, Option<usize>)>,
        ticks: u64,
    ) {
        if id < self.since {
            return;
        }
        for (kind, count) in counts {
            self.known.insert((kind, namespace.clone()), (count, ticks));
        }
    }
}

impl App {
    /// What the kinds suggested now are counted by.
    fn counted_kinds(&self) -> Vec<KindInfo> {
        let Some(prompt) = self.prompt.as_ref().filter(|p| p.mode == PromptMode::Command) else {
            return vec![];
        };
        let start = prompt.selected.saturating_sub(ASKED - 1);
        let shown = prompt.suggestions.iter().skip(start).take(ASKED);
        shown
            .filter(|s| !s.suggestion.group.is_empty())
            .filter_map(|s| self.registry.resolve(&s.suggestion.name).cloned())
            .collect()
    }

    fn count_key(&self, kind: &KindInfo) -> Key {
        (kind.qualified(), self.namespace.clone().filter(|_| kind.namespaced))
    }

    /// Asks for the counts the prompt lacks; the once-a-second tick calls
    /// it, so typing a word doesn't ask at every letter.
    pub(crate) fn ask_counts(&mut self) -> Vec<Effect> {
        if !self.connected {
            return vec![];
        }
        let ticks = self.ticks;
        let mut kinds = self.counted_kinds();
        kinds.retain(|k| {
            let known = self.counts.known.get(&self.count_key(k));
            known.is_none_or(|(_, asked)| ticks.saturating_sub(*asked) >= KEEP_TICKS)
        });
        // Cluster-wide kinds are counted apart, under no namespace.
        let (inside, wide): (Vec<_>, Vec<_>) = kinds.into_iter().partition(|k| k.namespaced);
        let mut effects = Vec::new();
        for (kinds, namespace) in [(inside, self.namespace.clone()), (wide, None)] {
            if kinds.is_empty() {
                continue;
            }
            // Asked: not again until it is old, the last count staying.
            for kind in &kinds {
                let key = (kind.qualified(), namespace.clone());
                self.counts.known.entry(key).or_insert((None, ticks)).1 = ticks;
            }
            effects.push(Effect::Counts { id: self.next_id(), kinds, namespace });
        }
        effects
    }

    /// Puts what is known beside the suggestions.
    pub(crate) fn count_suggestions(&mut self) {
        let counts: HashMap<String, usize> = self
            .prompt
            .iter()
            .flat_map(|p| &p.suggestions)
            .filter(|s| !s.suggestion.group.is_empty())
            .filter_map(|s| {
                let kind = self.registry.resolve(&s.suggestion.name)?;
                let count = self.open_count(kind).or_else(|| {
                    self.counts.known.get(&self.count_key(kind)).and_then(|(count, _)| *count)
                })?;
                Some((s.suggestion.name.clone(), count))
            })
            .collect();
        for s in self.prompt.iter_mut().flat_map(|p| &mut p.suggestions) {
            s.count = counts.get(&s.suggestion.name).copied();
        }
    }

    /// The rows of an open table of the kind in the current namespace.
    fn open_count(&self, kind: &KindInfo) -> Option<usize> {
        self.stack.iter().find_map(|v| match v {
            View::Table(t) if !t.loading && t.stale.is_none() => match &t.source {
                Source::Kind { kind: k, scope, .. } if k == kind => {
                    let all = scope.labels.is_none() && scope.fields.is_none();
                    let here = !kind.namespaced || scope.namespace == self.namespace;
                    (all && here).then(|| t.table.total())
                }
                _ => None,
            },
            _ => None,
        })
    }
}
