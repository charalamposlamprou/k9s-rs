//! Things drawn over the view: confirmations, pickers, help.

use super::ViewId;

/// What happens when a confirmation is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    /// Show a Secret's values decoded.
    Reveal { view: ViewId },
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
    Help,
}
