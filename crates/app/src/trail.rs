//! Where `esc` goes from the first view: to what a `:` command replaced, one
//! step at a time, like a browser's back.

use model::feed::Scope;
use model::kinds::KindInfo;

use crate::{App, Effect, MAX_HISTORY, Source, View};

/// A view a `:` command replaced: enough to open it again.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    view: PlaceView,
    /// The current namespace then: a cluster-wide table has none of its own.
    namespace: Option<String>,
    filter: String,
    /// The command it was opened with, for `-`, `[` and `]`.
    command: Option<String>,
}

#[derive(Debug, Clone)]
enum PlaceView {
    Kind(Box<(KindInfo, Scope)>),
    Pulses(Option<String>),
    Contexts,
}

impl PlaceView {
    /// The same view, by the kind's name: what the cluster says a kind can do
    /// may have changed since.
    fn same(&self, other: &PlaceView) -> bool {
        match (self, other) {
            (PlaceView::Kind(a), PlaceView::Kind(b)) => {
                a.0.qualified() == b.0.qualified() && a.1 == b.1
            }
            (PlaceView::Pulses(a), PlaceView::Pulses(b)) => a == b,
            (PlaceView::Contexts, PlaceView::Contexts) => true,
            _ => false,
        }
    }
}

impl App {
    /// The first view of the stack, as a place to come back to.
    fn place(&self) -> Option<Place> {
        let (view, filter) = match self.stack.first()? {
            View::Pulses(p) => (PlaceView::Pulses(p.namespace.clone()), String::new()),
            View::Table(t) => {
                let view = match &t.source {
                    Source::Kind { kind, scope, .. } => {
                        PlaceView::Kind(Box::new((kind.clone(), scope.clone())))
                    }
                    Source::Contexts => PlaceView::Contexts,
                    _ => return None,
                };
                (view, t.table.filter_text().to_string())
            }
            _ => return None,
        };
        let command = self.current_view.clone().filter(|_| matches!(view, PlaceView::Kind(..)));
        Some(Place { view, namespace: self.namespace.clone(), filter, command })
    }

    /// Remembers the first view before a command replaces it.
    pub(crate) fn leave(&mut self) {
        let Some(place) = self.place() else { return };
        self.trail.push(place);
        if self.trail.len() > MAX_HISTORY {
            self.trail.remove(0);
        }
    }

    /// The last place left that isn't the one on screen.
    fn way_back(&self) -> Option<usize> {
        let here = self.place().map(|p| p.view);
        self.trail.iter().rposition(|p| here.as_ref().is_none_or(|h| !h.same(&p.view)))
    }

    /// `esc` has somewhere to go.
    pub fn can_go_back(&self) -> bool {
        self.stack.len() > 1 || self.way_back().is_some()
    }

    /// Opens the last place left; nothing when there is none.
    pub(crate) fn go_back(&mut self) -> Vec<Effect> {
        let Some(i) = self.way_back() else { return vec![] };
        let mut trail = std::mem::take(&mut self.trail);
        trail.truncate(i + 1);
        let Some(place) = trail.pop() else { return vec![] };
        self.namespace = place.namespace;
        let effects = match place.view {
            PlaceView::Contexts => self.open_contexts(),
            PlaceView::Pulses(namespace) => {
                self.namespace = namespace;
                self.open_pulses()
            }
            PlaceView::Kind(kind) => {
                let (kind, scope) = *kind;
                // As the cluster describes it now; by itself, not through an alias.
                let name = kind.qualified();
                let now = self.registry.kinds().iter().find(|k| k.qualified() == name);
                let kind = now.cloned().unwrap_or(kind);
                if kind.namespaced {
                    self.namespace = scope.namespace.clone();
                    self.last_kind = kind.qualified();
                }
                let mut effects = self.clear_stack();
                effects.extend(self.push_scoped(kind, scope, None));
                effects
            }
        };
        if !place.filter.is_empty() {
            self.set_filter(&place.filter);
        }
        if let Some(command) = place.command {
            if let Some(i) = self.history.iter().position(|h| *h == command) {
                self.history_pos = i;
            }
            if self.current_view.as_ref() != Some(&command) {
                self.previous_view = self.current_view.replace(command);
            }
        }
        // Going back leaves nothing to go back to.
        self.trail = trail;
        effects
    }
}
