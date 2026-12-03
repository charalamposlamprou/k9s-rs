//! Things drawn over the view: confirmations, pickers, help.

use super::ViewId;
use super::views::ObjectRef;
use crate::model::drain::DrainPlan;
use crate::model::registry::ResourceKind;

/// What happens when a confirmation is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    /// Show a Secret's values decoded.
    Reveal {
        view: ViewId,
    },
    /// `force` is a kill: grace period 0.
    DeleteMany {
        targets: Vec<ObjectRef>,
        force: bool,
    },
    Cordon {
        node: String,
        on: bool,
    },
    Drain {
        node: String,
        plan: DrainPlan,
    },
    Trigger {
        target: ObjectRef,
        jobs_kind: ResourceKind,
    },
    Rollback {
        target: ObjectRef,
        revision: i64,
        template: serde_json::Value,
    },
    Scale(ObjectRef, i32),
    Restart(ObjectRef),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    /// The button that carries out the action, e.g. "Delete".
    pub yes: String,
    /// Starts on Cancel, so a stray Enter does nothing.
    pub focus_yes: bool,
    pub action: Pending,
}

/// What a pick is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickFor {
    Logs { namespace: String, pod: String, previous: bool },
    Shell { namespace: String, pod: String },
}

/// A one-line text box: the number of replicas to scale to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub title: String,
    pub label: String,
    pub input: String,
    pub target: ObjectRef,
    pub current: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    pub title: String,
    pub items: Vec<String>,
    pub selected: usize,
    pub action: PickFor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    Confirm(Confirm),
    Pick(Picker),
    Input(Input),
    Help,
}
