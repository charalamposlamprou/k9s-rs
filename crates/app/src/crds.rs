//! The kinds follow the cluster: a watch on its CRDs, their names and times
//! only, says when to discover again. Where that watch is refused, a name
//! nobody knows does.

use std::collections::{HashMap, HashSet};

use model::feed::{Scope, WatchEvent};

use crate::{App, Effect, Id};

/// Ticks between a CRD and the discovery it asks for: a few often come
/// together, and the server takes a moment to serve one.
const SETTLE_TICKS: u64 = 2;
/// The most ticks one waits while others keep changing.
const LONGEST_WAIT: u64 = 10;
/// Discoveries tried again for a CRD that isn't served yet, or after one that
/// failed.
const TRIES: u8 = 5;

#[derive(Debug, Default)]
pub(crate) struct Crds {
    watch: Option<Id>,
    /// Lost or refused.
    broken: bool,
    /// By uid: a delete names no more.
    names: Option<HashMap<String, String>>,
    /// Those that aren't served yet.
    new: HashSet<String>,
    tries: u8,
    /// The tick to discover at.
    due: Option<u64>,
    /// Since when a change waits for it.
    since: Option<u64>,
    /// Asked for a change, and not answered yet.
    asking: bool,
    /// The command whose kind nobody knew, to run once discovery answers.
    asked: Option<String>,
}

impl Crds {
    fn discover_soon(&mut self, now: u64) {
        let since = *self.since.get_or_insert(now);
        self.due = Some((now + SETTLE_TICKS).min(since + LONGEST_WAIT));
    }

    /// Once more, up to `TRIES` times; false when that was it.
    fn try_again(&mut self, now: u64) -> bool {
        let again = self.tries < TRIES;
        if again {
            self.tries += 1;
            self.discover_soon(now);
        }
        again
    }
}

impl App {
    /// Starts the watch, once the cluster's kinds are known.
    pub(crate) fn watch_crds(&mut self) -> Vec<Effect> {
        if self.crds.watch.is_some() {
            return vec![];
        }
        let name = "customresourcedefinitions.apiextensions.k8s.io";
        let Some(kind) = self.registry.resolve(name).cloned() else { return vec![] };
        let id = self.next_id();
        self.crds.watch = Some(id);
        vec![Effect::Watch { id, kind, scope: Scope::default() }]
    }

    /// The same watch from the start, after the server was gone.
    pub(crate) fn watch_crds_again(&mut self) -> Vec<Effect> {
        let Some(old) = self.crds.watch.take() else { return vec![] };
        let mut effects = vec![Effect::Stop(old)];
        effects.extend(self.watch_crds());
        effects
    }

    /// Takes the watch's events; false when `id` isn't it.
    pub(crate) fn crds_event(&mut self, id: Id, event: &WatchEvent) -> bool {
        if self.crds.watch != Some(id) {
            return false;
        }
        let crds = &mut self.crds;
        let mut changed = false;
        match event {
            WatchEvent::Columns(_) => {}
            WatchEvent::Stale(_) => crds.broken = true,
            WatchEvent::Replace(rows) => {
                crds.broken = false;
                let now: HashMap<_, _> =
                    rows.iter().map(|r| (r.uid.clone(), r.name.clone())).collect();
                // Discovery has just seen the first list, but for those
                // not served then.
                let unknown = now.values().filter(|name| self.registry.resolve(name).is_none());
                crds.new = unknown.cloned().collect();
                changed = !crds.new.is_empty()
                    || crds.asking
                    || crds.names.as_ref().is_some_and(|before| *before != now);
                crds.names = Some(now);
            }
            WatchEvent::Changes { upserts, deletes } => {
                crds.broken = false;
                let names = crds.names.get_or_insert_default();
                for row in upserts {
                    // One changed may serve another version now.
                    changed = true;
                    if names.insert(row.uid.clone(), row.name.clone()).is_none() {
                        crds.new.insert(row.name.clone());
                    }
                }
                for uid in deletes {
                    if let Some(name) = names.remove(uid) {
                        crds.new.remove(&name);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            crds.tries = 0;
            crds.discover_soon(self.ticks);
        }
        true
    }

    pub(crate) fn crds_tick(&mut self) -> Option<Effect> {
        self.crds.due.take_if(|due| *due <= self.ticks)?;
        self.crds.since = None;
        self.crds.asking = true;
        Some(Effect::Discover)
    }

    /// Discovery answered: a new CRD it lacks is asked for again, and the
    /// command that waited for it runs.
    pub(crate) fn crds_discovered(&mut self) -> Vec<Effect> {
        let mut effects = self.watch_crds();
        effects.extend(self.watch_namespaces());
        self.crds.asking = false;
        self.crds.new.retain(|name| self.registry.resolve(name).is_none());
        if !self.crds.new.is_empty() && self.crds.due.is_none() && !self.crds.try_again(self.ticks)
        {
            self.crds.new.clear();
        }
        if let Some(command) = self.crds.asked.take() {
            let word = command.split_whitespace().next().unwrap_or_default().to_string();
            if self.registry.resolve(&word).is_some() {
                effects.extend(self.command(&command));
            } else {
                self.flash_error(format!("no resource named {word:?}"));
            }
        }
        effects
    }

    /// Discovery failed, which is said: the command that waited is dropped,
    /// and what a change asked for is asked again.
    pub(crate) fn crds_undiscovered(&mut self) {
        self.crds.asked = None;
        if self.crds.asking && self.crds.due.is_none() {
            self.crds.try_again(self.ticks);
        }
    }

    /// A kind nobody knows: without the watch the cluster may have it since,
    /// so `command` waits for another discovery.
    pub(crate) fn discover_for(&mut self, command: &str) -> Option<Effect> {
        let watched = self.crds.watch.is_some() && !self.crds.broken;
        if watched || !self.discovered || self.crds.asked.is_some() {
            return None;
        }
        self.crds.asked = Some(command.to_string());
        Some(Effect::Discover)
    }
}
