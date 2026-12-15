//! Things drawn over the view: confirmations, pickers, help.

use std::cell::Cell;

use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

use super::ViewId;
use super::views::ObjectRef;
use crate::model::ports::PortChoice;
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
        pods_kind: ResourceKind,
    },
    Trigger {
        target: ObjectRef,
        jobs_kind: ResourceKind,
    },
    Rollback {
        target: ObjectRef,
        current: i64,
        revision: i64,
        template: serde_json::Value,
    },
    Scale(ObjectRef, i32),
    Restart(ObjectRef),
    /// A refresh, sync or terminate of an Argo CD Application: `patch`.
    AppAction {
        target: ObjectRef,
        action: crate::model::argo::AppAction,
        patch: serde_json::Value,
        /// The explain view it was asked from, to look again after a refresh.
        explain: Option<ViewId>,
    },
    /// A promote, full promote, abort or retry of an Argo Rollout, as
    /// `confirmed` asked it; re-checked against the Rollout right before
    /// each patch.
    RolloutAction {
        target: ObjectRef,
        action: crate::model::argo::RolloutAction,
        confirmed: String,
        /// The explain view it was asked from, to look again afterwards.
        explain: Option<ViewId>,
    },
    /// Edit and shell ask only when a guardrail says so.
    Edit(ObjectRef),
    /// `ctrl-d` in `:ctx`: what goes from the kubeconfig, as the confirm
    /// listed it.
    DeleteContext(crate::cluster::kubeconfig_edit::Removal),
    /// A shell in `pod`: the one container, else a pick of `containers`.
    Shell {
        namespace: String,
        pod: String,
        containers: Vec<String>,
    },
    /// A helper pod `name` that mounts `pvc` read-only, as the dialog said.
    BrowsePvc {
        namespace: String,
        pvc: String,
        image: String,
        root: bool,
        placement: crate::model::pvc_browse::Placement,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    /// The button that carries out the action, e.g. "Delete".
    pub yes: String,
    /// Starts on Cancel, so a stray Enter does nothing.
    pub focus_yes: bool,
    /// What a guardrail wants typed before the action goes ahead: the
    /// object's name, or how many objects there are.
    pub typed: Option<String>,
    /// What has been typed so far.
    pub input: String,
    pub action: Pending,
}

/// What a pick is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickFor {
    /// `containers` are the names behind the items, which may say more.
    Logs {
        namespace: String,
        pod: String,
        previous: bool,
        containers: Vec<String>,
    },
    Shell {
        namespace: String,
        pod: String,
    },
    /// A port of `target`, a pod or a service, to forward.
    Forward {
        target: ObjectRef,
        choices: Vec<ForwardChoice>,
    },
}

/// A port `shift-f` offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardChoice {
    pub port: PortChoice,
    /// A service port's targetPort; `None` for a pod's port.
    pub target_port: Option<IntOrString>,
}

/// A forward that only lacks its local port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardStart {
    pub namespace: String,
    pub pod: String,
    /// The port on the pod.
    pub remote: u16,
    /// "pod shop/web-1", "svc shop/web".
    pub target_label: String,
    /// The pod or service it was started on.
    pub kind: crate::model::ports::ForwardTarget,
}

/// What a number typed in an [`Input`] is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputFor {
    /// The replicas to scale `target` to; it has `current` now, and its
    /// tracking names Argo CD app `tracked`.
    Scale { target: ObjectRef, current: Option<i32>, tracked: Option<String> },
    /// The port to forward on a pod that declares none.
    RemotePort { pod: ObjectRef },
    /// The local port of a forward.
    LocalPort(ForwardStart),
}

/// A one-line text box for a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub title: String,
    pub label: String,
    pub input: String,
    /// Why the last enter was refused (or the forward failed), shown under
    /// the input.
    pub error: Option<String>,
    pub action: InputFor,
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

/// `?`: what is typed in its search, and a section jump waiting for the
/// next draw (which knows where the sections lie).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelpState {
    pub query: String,
    /// The search input has the keys.
    pub typing: bool,
    /// Section titles to move by since the last draw: `]` adds one, `[`
    /// takes one.
    pub jump: Cell<i8>,
}
