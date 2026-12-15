//! The sections of `?`: the keys of the view on top first, then the
//! general ones. The kind-specific predicates are shared with the key grid
//! (see [`KindKeys`]), so the two can't drift apart; a test checks that
//! every key the grid offers is listed here.

use crate::app::{App, HelmDoc, TableMode, TextKind, View};
use crate::model::registry::ResourceKind;
use crate::model::revisions::WorkloadKind;

pub type Keys = Vec<(&'static str, &'static str)>;

pub struct Section {
    pub title: String,
    pub keys: Keys,
}

/// Which kind-specific keys a resource table has.
#[derive(Debug, Clone, Copy)]
pub struct KindKeys {
    pub pods: bool,
    pub forward: bool,
    pub scale: bool,
    pub drain: bool,
    pub trigger: bool,
    pub rollback: bool,
    pub restart: bool,
    /// An events table is a document: `F` is fullscreen there.
    pub events: bool,
    /// `^k` kills a pod: the one kind a grace period of 0 is for.
    pub kill: bool,
    /// `J` jumps to the controller that owns the object; namespaces, nodes
    /// and events have none.
    pub owner: bool,
    /// `E` events and `X` explain are about an object; an event is neither.
    pub explain: bool,
    /// An Argo CD Application: `r` refresh, `R` hard refresh, `s` sync,
    /// `t` terminate.
    pub argo_app: bool,
    /// An Argo Rollout: `p` promote, `^p` full promote, `a` abort, `r` retry.
    pub rollout: bool,
    /// `h` history: an Argo CD Application's deploys, or a Rollout's,
    /// Deployment's, StatefulSet's or DaemonSet's revisions.
    pub history: bool,
    /// `x` xray: workloads, pods, Services, Applications, and what pods use.
    pub xray: bool,
    /// `b` browse: a PVC's volume, in a read-only helper pod.
    pub pvc: bool,
}

impl KindKeys {
    pub fn of(k: &ResourceKind) -> Self {
        Self {
            pods: k.is("", "pods"),
            forward: k.is("", "pods") || k.is("", "services"),
            scale: k.group == "apps" && k.plural != "daemonsets",
            drain: k.is("", "nodes"),
            trigger: k.is("batch", "cronjobs"),
            rollback: k.is("apps", "deployments"),
            restart: k.group == "apps" && k.plural != "replicasets",
            events: k.is("", "events"),
            kill: k.is("", "pods"),
            owner: !(k.is("", "namespaces") || k.is("", "nodes") || k.is("", "events")),
            explain: !k.is("", "events"),
            argo_app: k.is("argoproj.io", "applications"),
            rollout: k.is("argoproj.io", "rollouts"),
            history: k.is("argoproj.io", "applications") || WorkloadKind::of(&k.group, &k.plural).is_some(),
            xray: !crate::model::xray::needs(k).is_empty(),
            pvc: k.is("", "persistentvolumeclaims"),
        }
    }
}

/// An Argo CD Application's change keys, in its table and its explain.
const ARGO_APP_KEYS: [(&str, &str); 4] = [
    ("r", "refresh: Argo CD compares the app with git again (asks first); in explain, then the report"),
    ("R", "hard refresh: the same, generating the manifests again (asks first)"),
    ("s", "sync to the target revision, pruning as the sync policy says (asks first)"),
    ("t", "terminate: stop the running sync (asks first)"),
];

/// `h` on an Argo CD Application: in its table, its resources and its explain.
const HISTORY: &str = "history of the app: what was deployed and when, newest first";

/// `h` on a Rollout, Deployment, StatefulSet or DaemonSet: in its table, its
/// explain and its row among an app's resources.
const WORKLOAD_HISTORY: &str = "history of the workload: its revisions, their images and state, newest first";

/// `h` where it opens: an app's history, or a workload's.
fn history_text(kind: &ResourceKind) -> &'static str {
    if kind.is("argoproj.io", "applications") { HISTORY } else { WORKLOAD_HISTORY }
}

/// `x` in a table of a kind Xray draws.
const XRAY: &str = "xray: how the object relates, as a tree: what it runs and uses, or what uses it";

/// An Argo Rollout's change keys, in its table, its explain and its row
/// among an app's resources.
pub const ROLLOUT_KEYS: [(&str, &str); 4] = [
    ("p", "promote: go on past the current pause (asks first)"),
    ("^p", "full promote: skip the remaining steps, all traffic to the new version (asks first)"),
    ("a", "abort the update: traffic back to the stable version (asks first)"),
    ("r", "retry an aborted update from the first step (asks first)"),
];

/// "Pods", "CronJobs", "Ingresses", "NetworkPolicies".
fn plural_title(kind: &str) -> String {
    if kind.ends_with('s') || kind.ends_with("sh") || kind.ends_with("ch") || kind.ends_with('x') {
        format!("{kind}es")
    } else if let Some(stem) = kind.strip_suffix('y').filter(|_| !kind.ends_with("ay") && !kind.ends_with("ey")) {
        format!("{stem}ies")
    } else {
        format!("{kind}s")
    }
}

/// A row of an app's resources that is a Rollout in this cluster, which
/// its keys act on.
pub fn local_rollout(row: &crate::model::row::Row) -> bool {
    crate::model::argo::is_rollout_row(row) && row.cluster.is_none()
}

/// The section of the view on top: its title and only the keys valid there.
fn view_section(app: &App) -> Section {
    let mut keys: Keys = Vec::new();
    let title = match app.top() {
        Some(View::Table(t)) => match &t.mode {
            TableMode::Contexts => {
                keys.push(("enter", "switch to the selected context"));
                keys.push(("r", "read the kubeconfig's contexts again (also when :ctx opens)"));
                // `--readonly` refuses it; an empty picker has nothing to delete.
                if !app.cli_readonly && !t.model.is_empty() {
                    keys.push(("^d", "delete from the kubeconfig (asks; backs it up first)"));
                }
                "Contexts".to_owned()
            }
            TableMode::Forwards => {
                keys.push(("^d", "stop the selected port-forward (nothing in the cluster changes)"));
                "Port-forwards (:pf)".to_owned()
            }
            TableMode::AppResources { app: of } => {
                keys.extend([
                    ("enter", "open the resource as its own table does; a child app: its resources"),
                    ("y", "YAML"),
                    ("d", "describe"),
                    ("X", "explain: what is wrong with the object, worst first"),
                    ("D", "drift: the fields Argo CD set that differ live now, against what it last applied"),
                    ("x", "xray of the resource, as from its own table; a child app: its tree"),
                    ("l p", "logs, previous logs (of a pod)"),
                    ("c", "copy the selected name to the clipboard"),
                    ("h", "history of the selected app or workload (its revisions), else this app: what was deployed and when"),
                ]);
                // A Rollout's row takes its keys.
                if !app.readonly && t.model.selected().is_some_and(|r| local_rollout(r)) {
                    keys.extend(ROLLOUT_KEYS);
                }
                format!("Resources of {}", of.name)
            }
            TableMode::AppHistory { app: of } => {
                keys.extend([
                    ("c", "copy the compare link: what changed since the previous different revision (GitHub, GitLab); else the commit link"),
                    ("C", "copy the commit link of the deploy; without a link (a Helm chart, another host), its revision"),
                ]);
                format!("History of {}", of.name)
            }
            TableMode::WorkloadHistory { workload } => {
                keys.push(("c", "copy the revision's images, one per line"));
                format!("History of {}", workload.name)
            }
            TableMode::Releases => {
                keys.extend([
                    ("enter h", "history of the release: its revisions, newest first, ◆ on the deployed one"),
                    ("c", "copy the release's name"),
                ]);
                "Helm releases (:helm)".to_owned()
            }
            TableMode::ReleaseHistory { name, .. } => {
                keys.extend([
                    ("m", "manifest: every object Helm deployed for the revision, Secret values masked"),
                    ("n", "notes: the chart's notes, the values set masked"),
                    ("v", "values: the values set for the revision; strings masked, numbers, booleans and image tags shown"),
                    ("D", "compare the revision with the one before it, or the two marked: values by path, objects by line"),
                    ("space", "mark the revision and move down: with two marked, D compares those"),
                    ("c", "copy the revision's number (as helm rollback takes it)"),
                ]);
                format!("History of release {name}")
            }
            TableMode::Containers { .. } => {
                keys.extend([
                    ("enter", "logs of the container"),
                    ("l p", "logs, previous logs"),
                    ("y", "YAML"),
                    ("X", "explain: what is wrong with the object, worst first"),
                    ("E", "events of the selected object"),
                    ("c", "copy the selected name to the clipboard"),
                ]);
                if !app.readonly {
                    keys.push(("s", "shell in the container"));
                }
                "Containers".to_owned()
            }
            TableMode::Resource => {
                let k = KindKeys::of(&t.kind);
                keys.push(if k.drain {
                    ("enter", "pods on the node, in every namespace")
                } else if t.kind.is("argoproj.io", "applications") {
                    ("enter", "open the resources the app manages")
                } else {
                    ("enter", "open: pods of a workload, namespace or node, containers of a pod, logs of a container")
                });
                keys.extend([
                    ("y", "YAML"),
                    ("d", "describe"),
                    ("X", "explain: what is wrong with the object, worst first"),
                    ("E", "events of the selected object"),
                    ("J", "jump to the controller that owns the object (pod to replicaset, replicaset to deployment)"),
                    ("c", "copy the selected name to the clipboard"),
                    ("space", "mark the row and move down; ^space marks a range, ^\\ clears the marks"),
                ]);
                keys.retain(|(key, _)| match *key {
                    "X" | "E" => k.explain,
                    "J" => k.owner,
                    _ => true,
                });
                if k.history {
                    keys.push(("h", history_text(&t.kind)));
                }
                if k.xray {
                    keys.push(("x", XRAY));
                }
                if k.pods {
                    keys.push(("l p", "logs, previous logs"));
                }
                if k.forward {
                    keys.push(("F", "port-forward a port to 127.0.0.1; ⇄ marks the row, :pf lists them"));
                }
                if k.events {
                    keys.push(("F", "fullscreen: the events alone (esc or F again restores)"));
                }
                if !app.readonly {
                    keys.extend([
                        ("e", "edit in $KUBE_EDITOR / $EDITOR"),
                        ("^d", "delete the marked rows, or the selected one (asks first)"),
                    ]);
                    if k.kill {
                        keys.push(("^k", "kill: delete with grace period 0 (asks first)"));
                    }
                    if k.pods {
                        keys.push(("s", "shell in a pod or container"));
                    } else if k.scale {
                        keys.push(("s", "scale (asks for the count, then confirms)"));
                    }
                    if k.drain {
                        keys.extend([
                            ("u", "cordon or uncordon the node (asks first)"),
                            ("r", "drain the node: cordon, then evict its pods (asks first)"),
                        ]);
                    }
                    if k.trigger {
                        keys.push(("t", "trigger the cronjob now (asks first)"));
                    }
                    if k.rollback {
                        keys.push(("^l", "roll the deployment back to its previous revision (asks first)"));
                    }
                    if k.restart {
                        keys.push(("r", "restart (asks first)"));
                    }
                    if k.argo_app {
                        keys.extend(ARGO_APP_KEYS);
                    }
                    if k.rollout {
                        keys.extend(ROLLOUT_KEYS);
                    }
                    if k.pvc {
                        keys.push(("b", "browse the volume (read-only helper pod)"));
                    }
                }
                plural_title(&t.kind.kind)
            }
        },
        Some(View::Text(t)) => {
            keys.extend([("/", "search (a regex)"), ("n N", "next, previous match"), ("w", "wrap lines")]);
            if t.target.kind.is("", "secrets") && matches!(t.what, TextKind::Yaml { .. }) {
                keys.push(("x", "reveal or mask the Secret's values"));
            }
            if let Some(h) = &t.helm {
                keys.extend([
                    ("x", "reveal (asks first) or mask the values, in this view only; leaving it masks them"),
                    ("r", "re-read the revision's record from the cluster"),
                ]);
                if h.doc == HelmDoc::Values {
                    keys.push((
                        "a",
                        "computed: the chart's defaults with the values set merged in, or the user's alone",
                    ));
                }
            } else if t.what == TextKind::Config {
                keys.push(("e", "edit the config file; applied when saved, never saved broken"));
            } else if t.what == TextKind::Drift {
                keys.push(("r", "compare again: the app and the object fetched again"));
            } else if matches!(t.what, TextKind::WhatsNew | TextKind::CanI) {
                // Release notes: nothing to edit.
            } else if !app.readonly {
                keys.push(("e", "edit"));
            }
            keys.push(("F", "fullscreen: the view alone (esc or F again restores)"));
            match t.what {
                TextKind::Describe => "Describe".to_owned(),
                TextKind::Yaml { .. } => "YAML".to_owned(),
                TextKind::Config => "Config".to_owned(),
                TextKind::WhatsNew => "What's new".to_owned(),
                TextKind::Drift => "Drift".to_owned(),
                TextKind::CanI => "Can I".to_owned(),
                TextKind::Helm(_) => "Helm revision".to_owned(),
            }
        }
        Some(View::Logs(l)) => {
            if l.is_all() {
                keys.extend([
                    ("c", "all containers, or one: cycles through them"),
                    ("/", "filter the lines (the container's name too)"),
                ]);
            } else {
                keys.push(("/", "filter the lines"));
            }
            keys.extend([
                ("!", "only warnings and errors (with / too)"),
                ("f", "follow (G too); scrolling up pauses"),
                ("G", "jump to the newest line and follow"),
                ("0", "window: the tail (the default)"),
                ("1-5", "window: the last 1m, 5m, 15m, 1h, 6h"),
                ("t", "timestamps"),
                ("J", "pretty-print JSON lines"),
                ("w", "wrap lines"),
                ("F", "fullscreen: the view alone (esc or F again restores)"),
            ]);
            "Logs".to_owned()
        }
        Some(View::Explain(e)) => {
            keys.extend([
                ("enter", "describe the object a finding points at (a restart: its previous logs; a recent-evidence row: its events)"),
                ("l", "logs (the previous ones for a crash loop)"),
                ("E", "events behind a finding"),
                ("r", "refresh the report"),
                ("w", "clip or wrap the details"),
                ("F", "fullscreen: the view alone (esc or F again restores)"),
            ]);
            if KindKeys::of(&e.target.kind).history {
                keys.push(("h", history_text(&e.target.kind)));
            }
            if e.target.kind.is("argoproj.io", "applications") {
                keys.push(("D", "drift of the app's resource a finding points at"));
            }
            // An Application's keys are its table's: `r` refreshes the app,
            // then the report. Read-only, `r` is the report's alone.
            if e.target.kind.is("argoproj.io", "applications") && !app.readonly {
                keys.retain(|(k, _)| *k != "r");
                keys.extend(ARGO_APP_KEYS);
            }
            // A Rollout's too: `r` retries it.
            if e.target.kind.is("argoproj.io", "rollouts") && !app.readonly {
                keys.retain(|(k, _)| *k != "r");
                keys.extend(ROLLOUT_KEYS);
            }
            "Explain".to_owned()
        }
        Some(View::Xray(_)) => {
            keys.extend([
                ("space", "fold or unfold the node; a child app is fetched when first opened"),
                ("enter", "open the object as its own table does (pods of a workload, containers of a pod, an app's resources, else YAML); a container: its logs"),
                ("X", "explain the object"),
                ("y", "YAML"),
                ("d", "describe"),
                ("l", "logs of a pod or container"),
                ("/", "filter by name, keeping what the matches are under"),
                ("^z", "faults: only what is unhealthy, and what it is under"),
                ("r", "fetch everything again (folds are kept)"),
            ]);
            "Xray".to_owned()
        }
        Some(View::Pulses(_)) => {
            keys.extend([
                ("← → ↑ ↓ h j k l", "move between the tiles, and from the last row down into the warnings"),
                ("g G", "the first tile, the last warning"),
                ("enter", "a tile: its table, faults only when any fail or progress; a warning: its object's table"),
                ("0 1-9", "all namespaces, a namespace shown beside the breadcrumb: the pulses read again there"),
                ("→ ns", "Argo CD apps deploying into ns (wherever they live); enter: just those, in :apps"),
                ("r", "read every tile and the warnings again"),
                ("esc", "back"),
                ("✓ ◐ ✗ ●", "ok, progressing, failing, done: the health the tables colour rows by"),
                ("↻N/1h", "pods with a container that restarted in the last hour"),
                ("⟳", "the tile's watch dropped: its counts may be stale until it resumes"),
                ("no access", "you may not list the kind; the headline leaves it out"),
            ]);
            "Pulses".to_owned()
        }
        None => "Resources".to_owned(),
    };
    // Only while it does something, as the key grid.
    if let Some(login) = app.exec_login.as_ref().filter(|l| l.offered())
        && matches!(app.top(), Some(View::Table(_)) | None)
    {
        keys.push(match login.sso {
            Some(_) => {
                ("L", "log in: the AWS SSO session expired; run aws sso login with the terminal, then reconnect")
            }
            None => ("L", "log in: the credential plugin failed; run it with the terminal, then reconnect"),
        });
    }
    Section { title, keys }
}

/// The view's section, then Global, Tables, Documents, Logs, Commands.
pub fn sections(app: &App) -> Vec<Section> {
    let s = |title: &str, keys: Keys| Section { title: title.to_owned(), keys };
    vec![
        view_section(app),
        s(
            "Global",
            vec![
                (":", "command prompt (the forms are under Commands)"),
                ("?", "this help"),
                ("^e", "compact: hide the header and the key grid (again: show them)"),
                ("q ^c", "quit"),
            ],
        ),
        s(
            "Tables",
            vec![
                ("/", "filter; !x inverts"),
                ("/-l sel", "filter by label selector, applied on enter (/-l app=web,tier!=db)"),
                ("/-f text", "fuzzy filter on names: the letters in order (/-f wb1 finds web-1)"),
                ("esc", "clear the filter, then labels, then faults, then back"),
                ("j k ↑ ↓", "move"),
                ("pgup pgdn ^b ^f", "page"),
                ("g G", "top, bottom"),
                ("← →", "scroll wide tables by a column, NAME stays; shift-← shift-→: first, last"),
                ("[ ]", "back, forward through the commands you typed"),
                ("-", "the view you were on before"),
                ("^z", "show only rows that need attention"),
                ("0 1-9", "all namespaces, a namespace shown beside the breadcrumb"),
                ("N A S P C M", "sort by name, age, status, namespace, cpu, memory (again: reverse)"),
            ],
        ),
        s(
            "Documents",
            vec![
                ("/", "search (a regex); n N jump between matches"),
                ("j k ↑ ↓", "scroll"),
                ("pgup pgdn g G", "page, top, bottom"),
                ("F", "fullscreen in YAML, describe, logs, explain and events"),
            ],
        ),
        s(
            "Logs",
            vec![
                ("/", "filter the lines"),
                ("!", "only warnings and errors (with / too)"),
                ("f", "follow; G jumps to the newest line; scrolling up pauses"),
                ("0 1-5", "the tail; the last 1m, 5m, 15m, 1h, 6h"),
                ("t", "timestamps"),
                ("J", "pretty-print JSON lines"),
                ("w", "wrap lines"),
                ("c", "all of a pod's containers, or one: cycles"),
                ("l p", "logs, previous logs, from a pod or container"),
            ],
        ),
        s(
            "Commands",
            vec![
                (":", "a resource (:po shop /web app=web: ns, /filter, label selector; all)"),
                (":pf", "the port-forwards: ⇄ N in the header, ⇄! where one fails"),
                (":ctx", "the contexts; :ctx name switches"),
                (":explain", "explain the selected row, as X does"),
                (":diff", "an Argo CD app's resource's drift, as D does"),
                (":xray", "one relations tree per object: :xray deploy [ns|all] (x: a row's)"),
                (":pulses [ns|all]", "the cluster's health on one screen (also :pulse)"),
                (":skin", "a color skin; :skin name sets it"),
                (":config", "the settings in effect, and where each comes from"),
                (":whatsnew", "what changed in each version (also :changelog)"),
                (":can-i", "what you may do with this kind; :can-i delete pods [ns|all]: one answer"),
                (":helm", "Helm releases (ns, or all with -A); enter or h: a release's revisions"),
                (":q", "quit"),
            ],
        ),
    ]
}

/// Every key line, flat.
pub fn flat(app: &App) -> Keys {
    sections(app).into_iter().flat_map(|s| s.keys).collect()
}
