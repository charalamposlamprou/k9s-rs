//! The PODS column of the nodes table: how many pods each node runs,
//! finished ones included, counted from a pod watch that lives only as long
//! as the nodes table.

use std::collections::HashMap;

use model::feed::{Scope, WatchEvent};
use model::table::Row;

use crate::{App, Effect, Id, Source, View};

/// What a node pod-watch knows: each pod's node.
#[derive(Debug, Clone, Default)]
pub(crate) struct NodePods {
    node_column: Option<usize>,
    nodes: HashMap<String, String>,
}

impl NodePods {
    fn node_of(&self, row: &Row) -> Option<String> {
        let node = row.cells.get(self.node_column?)?;
        (!node.is_empty() && node != "<none>").then(|| node.clone())
    }

    fn counts(&self) -> HashMap<(Option<String>, String), String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for node in self.nodes.values() {
            *counts.entry(node.clone()).or_default() += 1;
        }
        counts.into_iter().map(|(node, n)| ((None, node), n.to_string())).collect()
    }
}

impl App {
    /// A nodes table also watches every pod, for PODS; `…` until listed.
    pub(crate) fn watch_node_pods(&mut self, nodes_watch: Id) -> Vec<Effect> {
        let Some(pods) = self.registry.resolve("pods").cloned() else { return vec![] };
        let id = self.next_id();
        let Some(view) = self.table_by_watch(nodes_watch) else { return vec![] };
        view.aux_watch = Some(id);
        view.set_extra("PODS", HashMap::new(), "…");
        self.node_pods.insert(id, NodePods::default());
        vec![Effect::Watch { id, kind: pods, scope: Scope::default() }]
    }

    /// Feeds the pod watch behind a PODS column. False when `id` is not one.
    pub(crate) fn node_pods_event(&mut self, id: Id, event: &WatchEvent) -> bool {
        let Some(state) = self.node_pods.get_mut(&id) else { return false };
        let mut missing = "0";
        match event {
            WatchEvent::Columns(columns) => {
                state.node_column = columns.iter().position(|c| c.eq_ignore_ascii_case("NODE"));
                return true;
            }
            WatchEvent::Replace(rows) => {
                state.nodes =
                    rows.iter().filter_map(|r| Some((r.uid.clone(), state.node_of(r)?))).collect();
            }
            WatchEvent::Changes { upserts, deletes } => {
                for uid in deletes {
                    state.nodes.remove(uid);
                }
                for row in upserts {
                    match state.node_of(row) {
                        Some(node) => state.nodes.insert(row.uid.clone(), node),
                        None => state.nodes.remove(&row.uid),
                    };
                }
            }
            // Not allowed to list pods: say so, keep the nodes.
            WatchEvent::Stale(reason) if reason.contains("forbidden") => {
                state.nodes.clear();
                missing = "?";
            }
            WatchEvent::Stale(_) => return true,
        }
        let counts = state.counts();
        if let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if t.aux_watch == Some(id) => Some(t),
            _ => None,
        }) {
            view.set_extra("PODS", counts, missing);
        }
        true
    }

    fn table_by_watch(&mut self, watch: Id) -> Option<&mut crate::TableView> {
        self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(t.source, Source::Kind { watch: w, .. } if w == watch) => {
                Some(t)
            }
            _ => None,
        })
    }
}
