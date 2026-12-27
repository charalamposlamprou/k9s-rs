//! Views read whole from the cluster (Helm releases, a release's revisions,
//! an Xray tree) kept live. Watches behind the view say when something
//! changed and send no data the view needs; the view is then read again,
//! one read at a time and spaced by how long the last one took.

use std::collections::HashSet;

use model::feed::{Scope, WatchEvent};
use model::kinds::KindInfo;

use crate::{App, Effect, Id, Source, View};

/// Ticks between two reads at the least, plus this many times what the last
/// one took.
const REST_TICKS: u64 = 2;
const REST_FACTOR: u64 = 5;
/// Ticks between reads while a watch is missing, broken or refused, and
/// after a read that failed.
const UNWATCHED_TICKS: u64 = 15;
/// A read with no answer after this many ticks is given up on.
const LOST_TICKS: u64 = 60;

/// What one followed view is waiting for.
#[derive(Debug, Clone)]
pub(crate) struct Follow {
    /// The view's id.
    view: Id,
    watches: Vec<(Id, KindInfo, Scope)>,
    /// Watches that lost the server or were refused.
    broken: HashSet<Id>,
    /// Something the view shows has no watch.
    partial: bool,
    /// Something changed since the last read began.
    changed: bool,
    /// The tick the read under way began.
    reading: Option<u64>,
    /// The tick of the last answer, and the first one to read again at.
    answered: u64,
    next: u64,
}

impl Follow {
    fn due(&self, now: u64) -> bool {
        if let Some(began) = self.reading {
            return now >= began + LOST_TICKS;
        }
        let unwatched = self.partial || !self.broken.is_empty();
        (self.changed && now >= self.next)
            || (unwatched && now >= self.next.max(self.answered + UNWATCHED_TICKS))
    }
}

/// The effect that reads a followed view.
fn read(view: &View) -> Option<(Id, Effect)> {
    match view {
        View::Xray(x) => {
            let (kind, namespace, name) = (x.kind.clone(), x.namespace.clone(), x.name.clone());
            Some((x.id, Effect::Xray { id: x.id, kind, namespace, name }))
        }
        View::Table(t) => match &t.source {
            Source::Helm { id, namespace } => {
                Some((*id, Effect::HelmReleases { id: *id, namespace: namespace.clone() }))
            }
            Source::HelmHistory { id, namespace, name } => {
                let (namespace, name) = (namespace.clone(), name.clone());
                Some((*id, Effect::HelmHistory { id: *id, namespace, name }))
            }
            _ => None,
        },
        _ => None,
    }
}

impl App {
    /// Reads the view just pushed, and again whenever one of `watches` says
    /// something changed. `partial` when they don't cover all it shows.
    pub(crate) fn follow(&mut self, watches: Vec<(KindInfo, Scope)>, partial: bool) -> Vec<Effect> {
        let Some((view, effect)) = self.stack.last().and_then(read) else { return vec![] };
        let watches: Vec<_> = watches.into_iter().map(|(k, s)| (self.next_id(), k, s)).collect();
        let mut effects = vec![effect];
        effects.extend(watches.iter().map(watch));
        self.follows.push(Follow {
            view,
            watches,
            broken: HashSet::new(),
            partial,
            changed: false,
            reading: Some(self.ticks),
            answered: self.ticks,
            next: self.ticks,
        });
        effects
    }

    /// `view` is closed: stops its watches, if it was followed.
    pub(crate) fn unfollow(&mut self, view: &View) -> Vec<Effect> {
        let Some((id, _)) = read(view) else { return vec![] };
        let Some(i) = self.follows.iter().position(|f| f.view == id) else { return vec![] };
        self.follows.remove(i).watches.into_iter().map(|(id, ..)| Effect::Stop(id)).collect()
    }

    /// Takes the events of the watches behind followed views. False when
    /// `id` is not one.
    pub(crate) fn follow_event(&mut self, id: Id, event: &WatchEvent) -> bool {
        let Some(f) = self.follows.iter_mut().find(|f| f.watches.iter().any(|w| w.0 == id)) else {
            return false;
        };
        match event {
            WatchEvent::Columns(_) => {}
            // The first list counts as a change too: something may have
            // happened between the view's read and the watch's start.
            WatchEvent::Replace(_) | WatchEvent::Changes { .. } => {
                f.broken.remove(&id);
                f.changed = true;
            }
            WatchEvent::Stale(_) => {
                f.broken.insert(id);
            }
        }
        true
    }

    /// An answer for `view` came in.
    pub(crate) fn follow_answered(&mut self, view: Id, ok: bool) {
        let now = self.ticks;
        let Some(f) = self.follows.iter_mut().find(|f| f.view == view) else { return };
        let took = f.reading.take().map_or(0, |began| now - began);
        f.answered = now;
        f.next = now + REST_TICKS + REST_FACTOR * took;
        if !ok {
            f.changed = true;
            f.next = f.next.max(now + UNWATCHED_TICKS);
        }
    }

    /// Each second: reads the view on top again if it is due. Views under it
    /// wait until they are on top.
    pub(crate) fn follow_tick(&mut self) -> Option<Effect> {
        let (view, effect) = self.stack.last().and_then(read)?;
        let now = self.ticks;
        let f = self.follows.iter_mut().find(|f| f.view == view)?;
        f.due(now).then(|| {
            f.changed = false;
            f.reading = Some(now);
            effect
        })
    }

    /// `r`: reads the view on top now, or once more after the read under way.
    pub(crate) fn follow_now(&mut self) -> Vec<Effect> {
        let Some((view, effect)) = self.stack.last().and_then(read) else { return vec![] };
        let now = self.ticks;
        let Some(f) = self.follows.iter_mut().find(|f| f.view == view) else { return vec![effect] };
        if f.reading.is_some() {
            f.changed = true;
            return vec![];
        }
        f.changed = false;
        f.reading = Some(now);
        vec![effect]
    }

    /// The server is back after an outage: every watch starts anew.
    pub(crate) fn follow_again(&mut self) -> Vec<Effect> {
        let mut follows = std::mem::take(&mut self.follows);
        let mut effects = Vec::new();
        for f in &mut follows {
            f.broken.clear();
            for w in &mut f.watches {
                effects.push(Effect::Stop(w.0));
                w.0 = self.next_id();
                effects.push(watch(w));
            }
        }
        self.follows = follows;
        effects
    }
}

fn watch((id, kind, scope): &(Id, KindInfo, Scope)) -> Effect {
    Effect::Watch { id: *id, kind: kind.clone(), scope: scope.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow() -> Follow {
        Follow {
            view: 1,
            watches: vec![],
            broken: HashSet::new(),
            partial: false,
            changed: false,
            reading: None,
            answered: 100,
            next: 102,
        }
    }

    #[test]
    fn a_change_is_read_after_a_rest_and_nothing_else_is() {
        let f = follow();
        assert!(!f.due(1000), "nothing changed");
        let f = Follow { changed: true, ..f };
        assert!(!f.due(101) && f.due(102));
        let f = Follow { reading: Some(102), ..f };
        assert!(!f.due(161) && f.due(162), "one read at a time, unless it is lost");
    }

    #[test]
    fn without_a_working_watch_it_reads_every_so_often() {
        let f = Follow { partial: true, ..follow() };
        assert!(!f.due(114) && f.due(115));
        let f = Follow { broken: [7].into(), ..follow() };
        assert!(!f.due(114) && f.due(115));
    }
}
