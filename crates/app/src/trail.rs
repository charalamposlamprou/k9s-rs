//! Where `esc` goes from the first view: to what a `:` command replaced, one
//! step at a time, like a browser's back.

use model::feed::Scope;
use model::kinds::KindInfo;

use crate::{App, Effect, MAX_HISTORY, Source, View};

/// A view a `:` command replaced: enough to open it again.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    view: PlaceView,
    filter: String,
    /// The command it was opened with, for `-`, `[` and `]`.
    command: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum PlaceView {
    Kind(Box<(KindInfo, Scope)>),
    Pulses(Option<String>),
    Contexts,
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
        Some(Place { view, filter, command })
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
        self.trail.iter().rposition(|p| Some(&p.view) != here.as_ref())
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
        let effects = match place.view {
            PlaceView::Contexts => self.open_contexts(),
            PlaceView::Pulses(namespace) => {
                self.namespace = namespace;
                self.open_pulses()
            }
            PlaceView::Kind(kind) => {
                let (kind, scope) = *kind;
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
