//! The cluster's namespaces, followed so that only those get a number key
//! and are remembered.

use std::collections::HashMap;

use model::feed::{Scope, WatchEvent};

use crate::{App, Effect, Id};

#[derive(Debug, Default)]
pub(crate) struct Namespaces {
    watch: Option<Id>,
    /// By uid: a delete names no more. `None` until they are listed, which is
    /// never without the right to.
    names: Option<HashMap<String, String>>,
}

impl App {
    /// Starts the watch, once the cluster's kinds are known.
    pub(crate) fn watch_namespaces(&mut self) -> Vec<Effect> {
        if self.namespaces.watch.is_some() {
            return vec![];
        }
        let core = |k: &&model::kinds::KindInfo| k.group.is_empty() && k.plural == "namespaces";
        let Some(kind) = self.registry.kinds().iter().find(core).cloned() else { return vec![] };
        let id = self.next_id();
        self.namespaces.watch = Some(id);
        vec![Effect::Watch { id, kind, scope: Scope::default() }]
    }

    /// The same watch from the start, after the server was gone.
    pub(crate) fn watch_namespaces_again(&mut self) -> Vec<Effect> {
        let Some(old) = self.namespaces.watch.take() else { return vec![] };
        let mut effects = vec![Effect::Stop(old)];
        effects.extend(self.watch_namespaces());
        effects
    }

    /// Takes the watch's events; false when `id` isn't it.
    pub(crate) fn namespaces_event(&mut self, id: Id, event: &WatchEvent) -> bool {
        if self.namespaces.watch != Some(id) {
            return false;
        }
        match event {
            // What was listed holds until the watch is back.
            WatchEvent::Columns(_) | WatchEvent::Stale(_) => return true,
            WatchEvent::Replace(rows) => {
                let all = rows.iter().map(|r| (r.uid.clone(), r.name.clone()));
                // Every cluster has some: an empty list says nothing.
                self.namespaces.names = (!rows.is_empty()).then(|| all.collect());
            }
            WatchEvent::Changes { upserts, deletes } => {
                let Some(names) = &mut self.namespaces.names else { return true };
                for uid in deletes {
                    names.remove(uid);
                }
                names.extend(upserts.iter().map(|r| (r.uid.clone(), r.name.clone())));
            }
        }
        self.check_favourites();
        true
    }

    /// Whether the cluster is known not to have `ns`.
    pub(crate) fn lacks_namespace(&self, ns: &str) -> bool {
        self.namespaces.names.as_ref().is_some_and(|all| !all.values().any(|n| n == ns))
    }

    /// Those that are gone lose their keys; the current one gets one if it is
    /// there.
    fn check_favourites(&mut self) {
        let mut favourites = std::mem::take(&mut self.favourites);
        let current = self.namespace.clone();
        let had_key = current.as_ref().is_some_and(|ns| favourites.contains(ns));
        favourites.retain(|f| !self.lacks_namespace(f));
        self.favourites = favourites;
        let Some(ns) = current else { return };
        if !self.lacks_namespace(&ns) {
            if !had_key {
                self.remember(&ns);
            }
        } else if had_key {
            self.warn_no_namespace(&ns);
        }
    }

    pub(crate) fn warn_no_namespace(&mut self, ns: &str) {
        self.flash_warn(format!("no namespace named {ns:?}"));
    }

    /// The namespace to start in next time: the current one, unless the
    /// cluster lacks it; then the one last used that it has.
    pub(crate) fn namespace_to_remember(&self) -> Option<String> {
        let current = self.namespace.clone()?;
        if !self.lacks_namespace(&current) {
            return Some(current);
        }
        Some(self.favourites.first().cloned().unwrap_or_else(|| "default".into()))
    }
}
