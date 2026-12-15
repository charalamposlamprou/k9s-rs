//! What can be on the view stack.

use std::collections::{BTreeSet, HashMap, VecDeque};

use regex::{Regex, RegexBuilder};

use super::{Effect, PulsesView, ViewId};
use crate::cluster::LogTarget;
use crate::feed::{PodCounts, WatchHealth};
use crate::model::argo;
use crate::model::explain::{Evidence, Finding};
use crate::model::filter::Filter;
use crate::model::helm;
use crate::model::pod_status::LastTermination;
pub use crate::model::registry::ObjectRef;
use crate::model::registry::ResourceKind;
use crate::model::row::Health;
use crate::model::table::TableModel;
use crate::model::xray::{self, Flat, Node, NodeKind, Objects};
use crate::xray_gather::{Gathered, XrayRoot};

/// The selector a watch uses: the drill-down's and the `/-l` one, both.
pub fn combined_selector(drill: Option<&str>, label: Option<&str>) -> Option<String> {
    match (drill, label) {
        (Some(d), Some(l)) => Some(format!("{d},{l}")),
        (d, l) => d.or(l).map(str::to_owned),
    }
}

/// What a table shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableMode {
    /// Objects of its kind.
    Resource,
    /// One row per container of a pod.
    Containers { pod: String },
    /// The kubeconfig's contexts.
    Contexts,
    /// The running port-forwards (`:pf`).
    Forwards,
    /// The resources an Argo CD Application manages, from its watched
    /// `status.resources`; each row acts on its own object.
    AppResources { app: ObjectRef },
    /// An Argo CD Application's deploys, from its watched `status.history`;
    /// a row is a deploy, not an object.
    AppHistory { app: ObjectRef },
    /// A Rollout's, Deployment's, StatefulSet's or DaemonSet's revisions,
    /// from the ReplicaSets or ControllerRevisions it owns; a row is a
    /// revision, not an object.
    WorkloadHistory { workload: ObjectRef },
    /// `:helm`: the Helm releases, from their records; a row is a release,
    /// not an object.
    Releases,
    /// A Helm release's revisions, from its records.
    ReleaseHistory { namespace: String, name: String },
}

impl TableMode {
    /// A history: rows are revisions (or deploys), newest first, the one
    /// running led by `◆`.
    pub fn is_history(&self) -> bool {
        matches!(self, Self::AppHistory { .. } | Self::WorkloadHistory { .. } | Self::ReleaseHistory { .. })
    }
}

pub struct TableView {
    pub id: ViewId,
    pub kind: ResourceKind,
    pub mode: TableMode,
    /// `None` is all namespaces; always `None` for cluster-scoped kinds.
    pub namespace: Option<String>,
    pub selector: Option<String>,
    /// `/-l selector`: a label selector the server applies, on top of
    /// `selector`.
    pub label_filter: Option<String>,
    /// The field selector the watch carries, e.g. an events view's
    /// `involvedObject.uid`; kept across re-watches.
    pub field_selector: Option<String>,
    /// What this was opened from, e.g. "deployment/web".
    pub parent: Option<String>,
    /// A nodes table's pods per node, for its PODS column; `None` on any
    /// other table.
    pub pod_counts: Option<PodCounts>,
    pub model: TableModel,
    pub health: WatchHealth,
    /// When it was opened, by the event clock (`None` before its first
    /// reading), for how long it has been loading.
    pub opened: Option<std::time::Instant>,
    /// Index of the first scrollable column shown; NAME (and NAMESPACE)
    /// stay pinned. The table clamps it as it draws.
    pub col_offset: usize,
    /// Columns scrolled out of sight on the (left, right), as last drawn.
    pub hidden_cols: (bool, bool),
    /// An app's resources as its watch gave them, before the child apps'
    /// health and its Rollouts' progress are laid over them; empty on any
    /// other table.
    pub managed: Vec<crate::model::row::RowRef>,
    /// The namespaces an app's Rollouts are read in, as last asked for.
    pub rollout_namespaces: std::collections::BTreeSet<String>,
    /// An app's Rollouts as last read.
    pub rollouts: argo::Rollouts,
    /// Why the table is empty, shown in its place: the picker's, when
    /// there's nothing to pick.
    pub note: Option<String>,
}

impl TableView {
    /// An app's resources as shown: as watched, with the child apps'
    /// health and the Rollouts' progress laid over them.
    pub fn managed_rows(&self, children: &argo::ChildApps) -> Vec<crate::model::row::RowRef> {
        argo::with_rollouts(&argo::with_children(&self.managed, children), &self.rollouts)
    }

    /// Reads an app's Rollouts where its resources now have them: in
    /// this cluster only (`kind`: the Rollouts it serves), and none once
    /// it has none. Asked only when that changes.
    pub fn watch_rollouts(&mut self, kind: Option<ResourceKind>) -> Option<Effect> {
        let local: Vec<_> = self.managed.iter().filter(|r| r.cluster.is_none()).cloned().collect();
        let namespaces = if kind.is_some() { argo::rollout_namespaces(&local) } else { Default::default() };
        if namespaces == self.rollout_namespaces {
            return None;
        }
        self.rollouts.retain(|(ns, _), _| namespaces.contains(ns));
        self.rollout_namespaces.clone_from(&namespaces);
        let kind = kind.filter(|_| !namespaces.is_empty()).map(Box::new);
        Some(Effect::WatchRollouts { view: self.id, kind, namespaces })
    }

    /// "pods(shop) deployment/web", for crumbs. An app's history names the
    /// app when what it was opened from doesn't: "microservice-a › history".
    pub fn title(&self) -> String {
        match (&self.mode, &self.parent) {
            (m, Some(p)) if m.is_history() => format!("{p} › {}", self.base_title()),
            (_, Some(p)) => format!("{} {p}", self.base_title()),
            (_, None) => self.base_title(),
        }
    }

    /// "pods(shop)", "pods(all)", "nodes", "containers(shop/web-1)", an
    /// app's resources by the app's name, after `applications(argocd)`, and
    /// its deploys (or a workload's or release's revisions) as "history",
    /// and `:helm` as "helm(shop)".
    pub fn base_title(&self) -> String {
        match (&self.mode, &self.namespace, self.kind.namespaced) {
            (TableMode::Contexts, ..) => "contexts".to_owned(),
            (TableMode::AppResources { app }, ..) => app.name.clone(),
            (m, ..) if m.is_history() => "history".to_owned(),
            (TableMode::Releases, Some(ns), _) => format!("helm({ns})"),
            (TableMode::Releases, None, _) => "helm(all)".to_owned(),
            (TableMode::Forwards, ..) => "portforwards".to_owned(),
            (TableMode::Containers { pod }, ns, _) => format!("containers({}/{pod})", ns.as_deref().unwrap_or("")),
            (_, _, false) => self.kind.plural.clone(),
            (_, Some(ns), true) => format!("{}({ns})", self.kind.plural),
            (_, None, true) => format!("{}(all)", self.kind.plural),
        }
    }

    /// An app's resources may be in any namespace, or none.
    pub fn shows_namespace(&self) -> bool {
        match self.mode {
            TableMode::AppResources { .. } => true,
            TableMode::Releases => self.namespace.is_none(),
            _ => self.mode == TableMode::Resource && self.kind.namespaced && self.namespace.is_none(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Yaml {
        reveal: bool,
    },
    Describe,
    /// `:config`: built in the app, never fetched.
    Config,
    /// `:whatsnew`: the changelog compiled in, never fetched.
    WhatsNew,
    /// `:can-i`: the access reviews' answers, built where they are asked.
    CanI,
    /// `D`: an Argo CD app's resource against what was last applied to it.
    Drift,
    /// `m`, `n`, `v` or `D` on a Helm release's revision: built from its
    /// record(s), which only the view keeps ([`HelmText`]).
    Helm(HelmDoc),
}

/// Which of a Helm revision's documents a view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelmDoc {
    Manifest,
    Notes,
    Values,
    /// Two revisions: what changed from the first to the second.
    Compare,
}

/// A Helm document view's revision(s): what was read of them, kept while
/// the view is open and dropped with it, and how they are shown. Nothing
/// of them is logged (`ReleaseDetail`'s `Debug` prints none of it).
#[derive(Debug)]
pub struct HelmText {
    pub doc: HelmDoc,
    pub release: String,
    /// The revisions shown, older first, and their records.
    pub revisions: Vec<i64>,
    pub records: Vec<ObjectRef>,
    /// As read, in the order of `records`; empty until read (or when the
    /// read failed).
    pub details: Vec<helm::ReleaseDetail>,
    /// `x`: values shown as they are, in this view only, until it is left.
    pub reveal: bool,
    /// `a`, in values: the chart's defaults with the user's merged in.
    pub computed: bool,
    /// What the values show masked, from the config.
    pub mode: crate::config::HelmValues,
}

impl HelmText {
    pub fn title(&self) -> String {
        let first = self.revisions.first().copied().unwrap_or_default();
        let last = self.revisions.last().copied().unwrap_or_default();
        match self.doc {
            HelmDoc::Manifest => helm::manifest_title(&self.release, last),
            HelmDoc::Notes => helm::notes_title(&self.release, last),
            HelmDoc::Values => helm::values_title(&self.release, last, self.computed),
            HelmDoc::Compare => helm::compare_title(&self.release, first, last),
        }
    }

    /// The document as it is to be shown now; `None` until read.
    pub fn document(&self) -> Option<String> {
        let reveal = self.reveal;
        Some(match (self.doc, &self.details[..]) {
            (HelmDoc::Manifest, [d]) => helm::manifest_doc(d, reveal),
            (HelmDoc::Notes, [d]) => helm::notes_doc(d, reveal),
            (HelmDoc::Values, [d]) => helm::values_doc(d, self.computed, reveal, self.mode),
            (HelmDoc::Compare, [a, b]) => helm::compare_doc(a, b, reveal, self.mode),
            _ => return None,
        })
    }
}

/// `/` in a text view: matches are highlighted, `n`/`N` jump between them.
#[derive(Debug, Clone)]
pub struct Search {
    pub raw: String,
    pub re: Regex,
    /// Line numbers with a match.
    pub matches: Vec<usize>,
    pub current: usize,
}

impl Search {
    pub fn new(raw: &str, lines: &[String]) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }
        let re = RegexBuilder::new(raw)
            .case_insensitive(true)
            .build()
            .or_else(|_| RegexBuilder::new(&regex::escape(raw)).case_insensitive(true).build())
            .ok()?;
        let matches = lines.iter().enumerate().filter(|(_, l)| re.is_match(l)).map(|(i, _)| i).collect();
        Some(Self { raw: raw.to_owned(), re, matches, current: 0 })
    }
}

pub struct TextView {
    pub id: ViewId,
    pub target: ObjectRef,
    /// A drift view's Argo CD Application, which `target` is one of the resources of.
    pub app: Option<ObjectRef>,
    pub what: TextKind,
    pub lines: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
    /// First line shown.
    pub top: usize,
    /// Lines that fit, from the last frame.
    pub height: usize,
    pub wrap: bool,
    pub search: Option<Search>,
    /// Bring the current match into view on the next frame, once the
    /// height is known.
    pub reveal_match: bool,
    /// A Helm document view's revision(s).
    pub helm: Option<Box<HelmText>>,
}

impl TextView {
    pub fn title(&self) -> String {
        let what = match self.what {
            TextKind::Yaml { reveal: false } => "yaml",
            TextKind::Yaml { reveal: true } => "yaml, decoded",
            TextKind::Describe => "describe",
            TextKind::Config => return "config".into(),
            TextKind::WhatsNew => return "what's new".into(),
            TextKind::CanI => return format!("can-i {}", self.target.name),
            TextKind::Helm(_) => return self.helm.as_ref().map(|h| h.title()).unwrap_or_default(),
            TextKind::Drift => {
                let t = &self.target;
                return match &t.namespace {
                    Some(ns) => format!("drift: {} {ns}/{}", t.kind.kind, t.name),
                    None => format!("drift: {} {}", t.kind.kind, t.name),
                };
            }
        };
        format!("{what} {}", self.target.label().split_once(' ').map_or("", |(_, n)| n))
    }

    /// A Helm document view's document, made again as it is to be shown
    /// now (nothing until its revisions are read).
    pub fn show_helm(&mut self) {
        if let Some(text) = self.helm.as_ref().and_then(|h| h.document()) {
            self.set_text(&text);
        }
    }

    /// What it shows now: `text`, its lines searched again.
    pub fn set_text(&mut self, text: &str) {
        self.lines = text.lines().map(str::to_owned).collect();
        self.error = None;
        let raw = self.search.as_ref().map(|s| s.raw.clone());
        if let Some(raw) = raw {
            self.set_search(&raw);
        }
        self.scroll(0);
    }

    pub fn scroll(&mut self, delta: isize) {
        let max = self.lines.len().saturating_sub(self.height.max(1));
        self.top = (self.top as isize + delta).clamp(0, max as isize) as usize;
    }

    pub fn set_search(&mut self, raw: &str) {
        self.search = Search::new(raw, &self.lines);
        self.jump(0);
    }

    /// Moves to the next (`1`) or previous (`-1`) match, or the current one (`0`).
    pub fn jump(&mut self, dir: isize) {
        let Some(s) = &mut self.search else { return };
        if s.matches.is_empty() {
            return;
        }
        let n = s.matches.len() as isize;
        s.current = ((s.current as isize + dir).rem_euclid(n)) as usize;
        self.reveal_match = true;
        self.show_match();
    }

    /// Scrolls so the current match is on screen, a third of the way down.
    pub fn show_match(&mut self) {
        let Some(line) = self.search.as_ref().and_then(|s| s.matches.get(s.current)).copied() else { return };
        if line < self.top || line >= self.top + self.height.max(1) {
            self.top = line.saturating_sub(self.height / 3);
            self.scroll(0);
        }
    }
}

/// Lines a log view keeps; older ones are dropped.
pub const LOG_LINES: usize = 10_000;

/// A line of a log view: kubelet's timestamp and the text, or a marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    /// The container it came from (into the view's `containers`); `None`
    /// in a one-container view, and for the view's own markers.
    pub source: Option<u8>,
    /// The lines pushed before it: what arrived while paused is new.
    seq: u64,
    /// It names its container itself (`install-otel exited…`), so it is
    /// drawn without the name in front.
    pub named: bool,
}

impl LogLine {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// A marker, or a line kubelet didn't stamp: nothing merges above it.
    fn barrier(&self) -> bool {
        LogView::is_mark(&self.text) || LogView::timestamp(&self.text).is_none()
    }
}

impl std::ops::Deref for LogLine {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl PartialEq<str> for LogLine {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for LogLine {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

/// How two kubelet timestamps order: RFC 3339 in UTC, the fraction's
/// trailing zeros trimmed (`…:01Z`, `…:01.5Z`, `…:01.123456789Z`).
fn ts_order(a: &str, b: &str) -> std::cmp::Ordering {
    fn split(t: &str) -> (&str, &str) {
        let t = t.strip_suffix('Z').unwrap_or(t);
        t.split_once('.').unwrap_or((t, ""))
    }
    fn pad(f: &str, digits: usize) -> impl Iterator<Item = u8> + '_ {
        f.bytes().chain(std::iter::repeat(b'0')).take(digits)
    }
    let ((sa, fa), (sb, fb)) = (split(a), split(b));
    let digits = fa.len().max(fb.len());
    sa.cmp(sb).then_with(|| pad(fa, digits).cmp(pad(fb, digits)))
}

pub struct LogView {
    pub id: ViewId,
    pub target: LogTarget,
    pub previous: bool,
    pub lines: VecDeque<LogLine>,
    /// All the pod's containers, when the view shows them all (`target`
    /// names none then); empty for one container.
    pub containers: Vec<String>,
    /// `c`: the one container shown, of `containers`.
    pub only: Option<u8>,
    /// The containers whose stream has ended, by index.
    done: Vec<bool>,
    /// Stick to the newest line. Off is "paused": lines keep arriving.
    pub follow: bool,
    pub timestamps: bool,
    pub wrap: bool,
    /// `J`: JSON lines drawn as `LEVEL message key=value…`.
    pub json: bool,
    /// The pretty form of lines (by index into `lines`) that start with
    /// `{`; `None` when they are not a JSON object. Cleared when lines
    /// are dropped, since the indexes move.
    pretty: std::cell::RefCell<std::collections::HashMap<usize, Option<std::rc::Rc<PrettyJson>>>>,
    pub filter: Option<Filter>,
    /// `!`: only lines that look like warnings or errors.
    pub severe: bool,
    /// The time window the stream was opened with, in seconds; `None` is
    /// the tail.
    pub window: Option<i64>,
    /// First line shown (into the filtered lines) when not following.
    pub top: usize,
    pub height: usize,
    /// Set when the stream stops: `None` if it simply ended.
    pub ended: Option<Option<String>>,
    /// Lines pushed so far, and the count when following was paused: the
    /// lines since then are the new ones.
    pushed: u64,
    paused_at: Option<u64>,
    /// How the container ended, for previous logs, when the pod says;
    /// and that as the title says it.
    pub last_termination: Option<(LastTermination, String)>,
    /// A line (into `lines`) shown in the error colour: the last error,
    /// jumped to when previous logs end. Cleared by the next key.
    pub highlight: Option<usize>,
    /// Columns the lines get, as last drawn; 0 before the first draw.
    pub width: usize,
}

impl LogView {
    pub fn new(id: ViewId, target: LogTarget, previous: bool) -> Self {
        Self {
            id,
            target,
            previous,
            lines: VecDeque::new(),
            containers: Vec::new(),
            only: None,
            done: Vec::new(),
            follow: true,
            timestamps: false,
            wrap: false,
            json: false,
            pretty: Default::default(),
            filter: None,
            severe: false,
            window: None,
            top: 0,
            height: 20,
            ended: None,
            pushed: 0,
            paused_at: None,
            last_termination: None,
            highlight: None,
            width: 0,
        }
    }

    /// Every container of `target`'s pod, each line prefixed with its own.
    pub fn all(id: ViewId, target: LogTarget, containers: Vec<String>) -> Self {
        let done = vec![false; containers.len()];
        Self { containers, done, ..Self::new(id, target, false) }
    }

    /// Whether it shows all of a pod's containers.
    pub fn is_all(&self) -> bool {
        !self.containers.is_empty()
    }

    /// The name a line is prefixed with, in an all-containers view.
    pub fn container(&self, source: Option<u8>) -> Option<&str> {
        self.containers.get(usize::from(source?)).map(String::as_str)
    }

    /// The prefix's width: the longest container name.
    pub fn name_width(&self) -> usize {
        self.containers.iter().map(|c| c.chars().count()).max().unwrap_or(0)
    }

    /// `c`: all containers, then each in turn, then all again.
    pub fn cycle_container(&mut self) {
        let n = self.containers.len();
        self.refilter(|l| {
            l.only = match l.only {
                None if n > 0 => Some(0),
                Some(i) if usize::from(i) + 1 < n => Some(i + 1),
                _ => None,
            }
        });
    }

    pub fn title(&self) -> String {
        let t = &self.target;
        let container = match t.container.as_deref() {
            Some(c) => format!(":{c}"),
            None if self.is_all() => match self.only {
                Some(i) => format!(" · {} ({} of {})", self.containers[usize::from(i)], i + 1, self.containers.len()),
                None => " · all containers".to_owned(),
            },
            None => String::new(),
        };
        let prev = match (&self.last_termination, self.previous) {
            (_, false) => String::new(),
            (Some((_, said)), true) => format!(" (previous · {said})"),
            (None, true) => " (previous)".to_owned(),
        };
        format!("logs {}/{}{container}{prev}", t.namespace, t.pod)
    }

    /// How the container ended, as of `now` (Unix seconds: the date shows
    /// unless that was today).
    pub fn set_last_termination(&mut self, info: LastTermination, now: i64) {
        let said = info.summary(now);
        self.last_termination = Some((info, said));
    }

    /// Once previous logs have all arrived: shows the last line at error
    /// or worse, highlighted, and says how the container ended and why,
    /// and whether that is a warning: anything but a known clean exit.
    /// With no such line the view stays at the end. `None` when there is
    /// nothing to say.
    pub fn jump_to_last_error(&mut self) -> Option<(String, bool)> {
        let found = self.lines.iter().enumerate().rev().find(|(_, l)| !Self::is_mark(l) && is_error(Self::message(l)));
        let mut said = Vec::new();
        let clean = self.last_termination.as_ref().is_some_and(|(t, _)| t.clean());
        if let Some((t, _)) = &self.last_termination {
            said.push(format!("ended: {}", t.cause()));
        }
        if let Some((raw, line)) = found {
            let shown = self.lines.iter().take(raw).filter(|l| self.visible(l)).count();
            let line = Self::message(line).trim();
            let prefix = said.iter().map(|s| s.chars().count() + 3).sum::<usize>() + "last error: ".len();
            let line = if self.width > prefix { fit(line, self.width - prefix) } else { line.to_owned() };
            said.push(format!("last error: {line}"));
            if self.visible(&self.lines[raw]) {
                self.pause();
                // Some of what led up to it above, what followed below.
                self.top = shown.saturating_sub(self.height / 2);
                self.highlight = Some(raw);
            }
        }
        (!said.is_empty()).then(|| (said.join(" · "), !clean))
    }

    /// The next line, as pushed now.
    fn line(&mut self, text: String, source: Option<u8>) -> LogLine {
        self.pushed += 1;
        LogLine { text, source, seq: self.pushed - 1, named: false }
    }

    pub fn push(&mut self, lines: Vec<String>) {
        for text in lines {
            let line = self.line(text, None);
            self.lines.push_back(line);
        }
        self.cap();
    }

    /// Lines from container `source` of an all-containers view, merged
    /// in by kubelet's timestamp: a backlog older than what is shown goes
    /// above it. Nothing merges above a marker; past the last one the
    /// lines are in time order, and so are `lines`.
    pub fn push_from(&mut self, source: u8, lines: Vec<String>) {
        let new: Vec<LogLine> = lines.into_iter().map(|t| self.line(t, Some(source))).collect();
        let Some(first) = new.first().and_then(|l| Self::timestamp(l)) else {
            self.lines.extend(new);
            return self.cap();
        };
        // Where the first new line goes: back from the end past the lines
        // newer than it, up to a barrier. Live lines stop at once.
        let mut a = self.lines.len();
        while a > 0
            && !self.lines[a - 1].barrier()
            && Self::timestamp(&self.lines[a - 1]).is_some_and(|t| ts_order(t, first).is_gt())
        {
            a -= 1;
        }
        if a == self.lines.len() {
            self.lines.extend(new);
            return self.cap();
        }
        // Merged: a paused view keeps the line on its top.
        let anchor = self.anchor().filter(|&raw| raw >= a);
        let tail: Vec<LogLine> = self.lines.drain(a..).collect();
        let mut shown_above = 0;
        let (mut tail, mut new) = (tail.into_iter().enumerate().peekable(), new.into_iter().peekable());
        loop {
            let take_new = match (tail.peek(), new.peek()) {
                (None, None) => break,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some((_, t)), Some(n)) => match (Self::timestamp(t), Self::timestamp(n)) {
                    (Some(t), Some(n)) => ts_order(n, t).is_lt(),
                    _ => false,
                },
            };
            if take_new {
                let line = new.next().expect("peeked");
                let above = anchor.is_some_and(|raw| tail.peek().is_some_and(|(i, _)| a + i <= raw));
                if above && self.visible(&line) {
                    shown_above += 1;
                }
                self.lines.push_back(line);
            } else {
                self.lines.push_back(tail.next().expect("peeked").1);
            }
        }
        self.top += shown_above;
        // The indexes moved.
        self.pretty.get_mut().clear();
        self.cap();
    }

    /// A marker from container `source`, or the view's own (`None`).
    pub fn mark_from(&mut self, source: Option<u8>, mark: &str) {
        let line = self.line(mark.to_owned(), source);
        self.lines.push_back(line);
        self.cap();
    }

    /// Container `source` has stopped logging: says how it exited, after
    /// its last line, and ends the view once every container has. An error
    /// (the pod is gone) ends the view at once, once.
    pub fn container_ended(&mut self, source: u8, error: Option<String>, how: &str) {
        if self.ended.is_some() {
            return;
        }
        if error.is_some() {
            self.ended = Some(error);
            return;
        }
        let Some(done) = self.done.get_mut(usize::from(source)) else { return };
        if std::mem::replace(done, true) {
            return;
        }
        let name = self.containers[usize::from(source)].clone();
        let at = self.lines.iter().rposition(|l| l.source == Some(source)).map_or(self.lines.len(), |i| i + 1);
        let anchor = self.anchor();
        let mut line = self.line(format!("{MARK_PREFIX}{name} exited{how}"), Some(source));
        line.named = true;
        let shown = anchor.is_some_and(|raw| at <= raw) && self.visible(&line);
        self.lines.insert(at, line);
        self.top += usize::from(shown);
        if at + 1 < self.lines.len() {
            self.pretty.get_mut().clear();
        }
        self.cap();
        if self.done.iter().all(|d| *d) {
            self.ended = Some(None);
        }
    }

    /// The line on top of a paused view, by index into `lines`.
    fn anchor(&self) -> Option<usize> {
        if self.follow {
            return None;
        }
        self.lines.iter().enumerate().filter(|(_, l)| self.visible(l)).nth(self.top).map(|(i, _)| i)
    }

    /// Drops the oldest lines past [`LOG_LINES`], whichever container's.
    fn cap(&mut self) {
        let excess = self.lines.len().saturating_sub(LOG_LINES);
        if excess > 0 {
            // `top` counts shown lines, so only the shown ones moving out
            // move it.
            let shown = self.lines.iter().take(excess).filter(|l| self.visible(l)).count();
            self.lines.drain(..excess);
            // At the cap every line index moves, so the whole cache goes;
            // only the lines on screen are parsed again.
            self.pretty.get_mut().clear();
            self.top = self.top.saturating_sub(shown);
        }
    }

    /// Turns `!` on or off. A paused view keeps the line at its top (or,
    /// if that one is now hidden, the next one shown).
    pub fn toggle_severe(&mut self) {
        self.refilter(|l| l.severe = !l.severe);
    }

    /// `esc`: drops the `/` filter, keeping the line on top.
    pub fn clear_filter(&mut self) {
        self.refilter(|l| l.filter = None);
    }

    /// Changes what shows; paused, the first line shown stays on top (or
    /// the next one that still shows).
    fn refilter(&mut self, change: impl FnOnce(&mut Self)) {
        let anchor = self.anchor();
        change(self);
        if let Some(raw) = anchor {
            self.top = self.lines.iter().take(raw).filter(|l| self.visible(l)).count();
        }
    }

    /// Stops following where the view is: lines keep arriving below.
    pub fn pause(&mut self) {
        if self.follow {
            self.follow = false;
            self.paused_at = Some(self.pushed);
        }
    }

    /// Follows again, at the newest line.
    pub fn resume(&mut self) {
        self.follow = true;
        self.paused_at = None;
    }

    /// Lines that arrived while paused and the filters show (markers
    /// aside).
    pub fn new_lines(&self) -> usize {
        let Some(at) = self.paused_at else { return 0 };
        // Merged lines may be anywhere, though most are at the end.
        self.lines.iter().filter(|l| l.seq >= at && !Self::is_mark(l) && self.visible(l)).count()
    }

    /// Empties the view for a stream reopened as `id` with `window`; the
    /// container, wrap, timestamps and filters stay.
    pub fn reopen(&mut self, id: ViewId, window: Option<i64>) {
        self.id = id;
        self.window = window;
        self.lines.clear();
        self.pretty.get_mut().clear();
        self.top = 0;
        self.ended = None;
        self.done.iter_mut().for_each(|d| *d = false);
        self.resume();
        if let Some(secs) = window {
            self.push(vec![Self::window_mark(secs)]);
        }
    }

    /// "5m", "1h".
    pub fn window_label(secs: i64) -> String {
        if secs % 3600 == 0 { format!("{}h", secs / 3600) } else { format!("{}m", secs / 60) }
    }

    /// The marker at the top of a windowed stream.
    pub fn window_mark(secs: i64) -> String {
        format!("{MARK_PREFIX}last {}", Self::window_label(secs))
    }

    /// A marker that says `text`, such as that the container is down.
    pub fn notice(text: &str) -> String {
        format!("{MARK_PREFIX}{text}")
    }

    /// The text after the timestamp kubelet puts in front.
    pub fn message(line: &str) -> &str {
        match Self::timestamp(line) {
            Some(ts) => &line[ts.len() + 1..],
            None => line,
        }
    }

    /// Stands in for the lines lost while the stream was down.
    pub const MARK: &'static str = "\u{1}reconnected";

    /// A line the view put there itself, never filtered out.
    pub fn is_mark(line: &str) -> bool {
        line.starts_with(MARK_PREFIX)
    }

    /// What a marker says, e.g. "reconnected".
    pub fn mark_text(line: &str) -> Option<&str> {
        line.strip_prefix(MARK_PREFIX)
    }

    /// The timestamp kubelet put in front of a line, if it did.
    pub fn timestamp(line: &str) -> Option<&str> {
        match line.split_once(' ') {
            Some((ts, _)) if ts.len() >= 20 && ts.as_bytes()[4] == b'-' && ts.ends_with('Z') => Some(ts),
            _ => None,
        }
    }

    /// Line `index` (kubelet timestamp and all) as pretty JSON, when `J`
    /// is on and the message is a JSON object. Parsed once per line.
    pub fn pretty(&self, index: usize, line: &str) -> Option<std::rc::Rc<PrettyJson>> {
        if !self.json {
            return None;
        }
        let msg = Self::message(line);
        if !msg.starts_with('{') {
            return None;
        }
        self.pretty.borrow_mut().entry(index).or_insert_with(|| PrettyJson::parse(msg).map(std::rc::Rc::new)).clone()
    }

    /// Whether the filters show `line`: `c`, then `!` and `/` (which
    /// sees the container's name too). Markers always show, unless they
    /// are a container's that `c` hides.
    pub fn visible(&self, line: &LogLine) -> bool {
        if let (Some(only), Some(source)) = (self.only, line.source)
            && only != source
        {
            return false;
        }
        if Self::is_mark(line) {
            return true;
        }
        let msg = Self::message(line);
        let name = self.container(line.source);
        (!self.severe || is_severe(msg))
            && self.filter.as_ref().is_none_or(|f| f.is_match_any([Some(msg), name].into_iter().flatten()))
    }
}

/// A JSON log line, taken apart for drawing.
pub struct PrettyJson {
    /// The line's own `ts` or `time`, as text.
    pub ts: Option<String>,
    /// The level, upper-cased, and how bad it is by the rule `!` uses.
    pub level: Option<(String, Severity)>,
    /// The message, then `key=value` for the other fields.
    pub body: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    Error,
    Warn,
    Other,
}

impl PrettyJson {
    /// `None` unless `msg` is a non-empty JSON object.
    pub fn parse(msg: &str) -> Option<Self> {
        let Fields(mut fields) = serde_json::from_str(msg.trim_end()).ok()?;
        if fields.is_empty() {
            return None;
        }
        let string = |raw: &serde_json::value::RawValue| -> Option<String> {
            raw.get().starts_with('"').then(|| serde_json::from_str(raw.get()).ok()).flatten()
        };
        let mut take = |keys: &[&str]| {
            let at = keys.iter().find_map(|k| fields.iter().position(|(f, v)| f == k && string(v).is_some()))?;
            string(&fields.remove(at).1)
        };
        // The same precedence `!` reads a level with.
        let level = take(&["level", "severity", "lvl"]).map(|l| (l.to_uppercase(), severity(msg)));
        let message = take(&["msg", "message"]);
        let ts = ["ts", "time"].iter().find_map(|k| fields.iter().position(|(f, _)| f == k)).map(|at| {
            let raw = fields.remove(at).1;
            string(&raw).unwrap_or_else(|| compact(raw.get()))
        });
        let mut body = message.map(|m| one_line(&m)).unwrap_or_default();
        for (k, v) in &fields {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&one_line(k));
            body.push('=');
            match string(v) {
                Some(s) => body.push_str(&one_line(&s)),
                None => body.push_str(&compact(v.get())),
            }
        }
        Some(Self { ts, level, body })
    }

    /// Characters drawn, with or without the line's own timestamp.
    pub fn width(&self, timestamps: bool) -> usize {
        let ts = if timestamps { self.ts.as_ref().map_or(0, |t| t.chars().count() + 1) } else { 0 };
        // Drawn padded to five characters so the messages line up.
        let level = self.level.as_ref().map_or(0, |(l, _)| l.chars().count().max(5) + 1);
        ts + level + self.body.chars().count()
    }
}

/// A JSON object's members in source order, values left as written.
struct Fields(Vec<(String, Box<serde_json::value::RawValue>)>);

impl<'de> serde::Deserialize<'de> for Fields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Fields;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Fields, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = m.next_entry()? {
                    fields.push(entry);
                }
                Ok(Fields(fields))
            }
        }
        d.deserialize_map(V)
    }
}

/// JSON text without the whitespace between tokens.
fn compact(json: &str) -> String {
    let (mut out, mut in_string, mut escaped) = (String::with_capacity(json.len()), false, false);
    for c in json.chars() {
        if in_string {
            in_string = c != '"' || escaped;
            escaped = c == '\\' && !escaped;
        } else if c == '"' {
            in_string = true;
        } else if c.is_whitespace() {
            continue;
        }
        out.push(c);
    }
    out
}

/// `s` with control characters (newlines, tabs, escapes) made visible.
fn one_line(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_owned();
    }
    s.chars().flat_map(|c| if c.is_control() { c.escape_default().collect() } else { vec![c] }).collect()
}

/// Markers start with a control character no log line does.
const MARK_PREFIX: char = '\u{1}';

/// Words, and JSON level values, that make a line a warning or worse.
const SEVERE: [&str; 9] = ["warn", "warning", "error", "err", "fatal", "panic", "exception", "critical", "crit"];

/// The words of [`SEVERE`] that are errors or worse, not warnings.
const ERROR: [&str; 7] = ["error", "err", "fatal", "panic", "exception", "critical", "crit"];

/// `s` in at most `room` characters, cut with "…".
fn fit(s: &str, room: usize) -> String {
    if s.chars().count() <= room {
        return s.to_owned();
    }
    let mut cut: String = s.chars().take(room.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Whether a log message looks like a warning or an error: one of
/// [`SEVERE`] as a whole word, in any case. A JSON object with a top-level
/// `level`, `severity` or `lvl` string is judged by that alone.
pub fn is_severe(message: &str) -> bool {
    severity(message) != Severity::Other
}

/// [`is_severe`], warnings left out: an error, fatal, panic…
pub fn is_error(message: &str) -> bool {
    severity(message) == Severity::Error
}

/// Level names a JSON or logfmt level value must be one of to decide.
const LEVELS: [&str; 13] = [
    "trace",
    "debug",
    "info",
    "notice",
    "warn",
    "warning",
    "error",
    "err",
    "fatal",
    "panic",
    "critical",
    "crit",
    "exception",
];

/// How bad a log message is, parsed once: by its JSON or logfmt level when
/// that is a known level name, else by the words in it.
pub fn severity(message: &str) -> Severity {
    let by_word = |w: &str| {
        if ERROR.iter().any(|x| x.eq_ignore_ascii_case(w)) {
            Severity::Error
        } else if SEVERE.iter().any(|x| x.eq_ignore_ascii_case(w)) {
            Severity::Warn
        } else {
            Severity::Other
        }
    };
    let known = |l: &str| LEVELS.iter().any(|x| x.eq_ignore_ascii_case(l));
    if message.trim_start().starts_with('{') {
        #[derive(serde::Deserialize)]
        struct Levels<'a> {
            #[serde(borrow, default)]
            level: Option<std::borrow::Cow<'a, str>>,
            #[serde(borrow, default)]
            severity: Option<std::borrow::Cow<'a, str>>,
            #[serde(borrow, default)]
            lvl: Option<std::borrow::Cow<'a, str>>,
        }
        if let Ok(l) = serde_json::from_str::<Levels>(message.trim())
            && let Some(level) = l.level.or(l.severity).or(l.lvl)
            && known(&level)
        {
            return by_word(&level);
        }
    }
    if let Some(level) = logfmt_level(message).filter(|l| known(l)) {
        return by_word(level);
    }
    message.split(|c: char| !(c.is_alphanumeric() || c == '_')).map(by_word).fold(Severity::Other, |worst, s| {
        match (worst, s) {
            (Severity::Error, _) | (_, Severity::Error) => Severity::Error,
            (Severity::Warn, _) | (_, Severity::Warn) => Severity::Warn,
            _ => Severity::Other,
        }
    })
}

/// The value of the first logfmt `level`, `lvl` or `severity` key; quoted
/// values may hold spaces and other `key=` text, which are not keys.
fn logfmt_level(message: &str) -> Option<&str> {
    let mut rest = message;
    loop {
        rest = rest.trim_start();
        let end = rest.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(rest.len());
        let (key, after) = rest.split_at(end);
        let Some(after) = after.strip_prefix('=') else {
            rest = after;
            if rest.is_empty() {
                return None;
            }
            continue;
        };
        let (value, tail) = if let Some(quoted) = after.strip_prefix('"') {
            let mut escaped = false;
            let close = quoted.char_indices().find(|&(_, c)| {
                let end = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                end
            });
            match close {
                Some((at, _)) => (&quoted[..at], &quoted[at + 1..]),
                None => (quoted, ""),
            }
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        if ["level", "lvl", "severity"].iter().any(|k| k.eq_ignore_ascii_case(key)) && !value.is_empty() {
            return Some(value);
        }
        rest = tail;
    }
}

/// What is wrong with an object, worst first.
pub struct ExplainView {
    pub id: ViewId,
    pub target: ObjectRef,
    /// `Pod/web is ImagePullBackOff (0/1 ready)`; not selectable.
    pub headline: String,
    /// Grouped, in the order they are drawn; headings are drawn from the groups, so the
    /// cursor, an index into this, never lands on one.
    pub findings: Vec<Finding>,
    pub selected: usize,
    /// A report is on its way; the old findings stay until it arrives.
    pub loading: bool,
    /// Why the last report failed; the findings are cleared with it.
    pub error: Option<String>,
    /// First finding shown.
    pub top: usize,
    /// Lines that fit, from the last frame.
    pub height: usize,
    /// Wrap the details (the default) instead of clipping them to one line.
    pub wrap: bool,
}

impl ExplainView {
    pub fn new(id: ViewId, target: ObjectRef) -> Self {
        Self {
            id,
            target,
            headline: String::new(),
            findings: Vec::new(),
            selected: 0,
            loading: true,
            error: None,
            top: 0,
            height: 20,
            wrap: true,
        }
    }

    /// "explain deployment/web", with the findings count once there are some. Recent
    /// evidence is not a finding and is not counted.
    pub fn title(&self) -> String {
        explain_title(&self.target.kind.singular, &self.target.name, &self.findings)
    }

    pub fn selected_finding(&self) -> Option<&Finding> {
        self.findings.get(self.selected)
    }

    /// In an Application's explain, the object the selected finding points
    /// at, as (plural, namespace, name), unless it's the app itself: one of
    /// its resources, whose drift `D` shows.
    pub fn drift_evidence(&self) -> Option<(&str, &Option<String>, &str)> {
        if !self.target.kind.is("argoproj.io", "applications") {
            return None;
        }
        let Evidence::Object { kind, namespace, name, .. } = &self.selected_finding()?.evidence else { return None };
        let itself = kind == "applications" && *name == self.target.name && *namespace == self.target.namespace;
        (!itself).then_some((kind.as_str(), namespace, name.as_str()))
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.findings.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }

    /// Findings per page for page up/down: each takes a few lines.
    pub fn page(&self) -> isize {
        (self.height / 3).max(1) as isize
    }
}

/// "explain deployment/web · 2 findings": the explain view's title, and
/// `k9s-rs explain`'s first line. Without findings yet (loading), just
/// what is explained; recent evidence is not a finding and is not counted.
pub fn explain_title(singular: &str, name: &str, findings: &[Finding]) -> String {
    let base = format!("explain {singular}/{name}");
    if findings.is_empty() {
        return base;
    }
    match findings.iter().filter(|f| f.counts()).count() {
        0 => format!("{base} · no findings"),
        1 => format!("{base} · 1 finding"),
        n => format!("{base} · {n} findings"),
    }
}

/// Past this many trees, a forest lists the first and `… and N more`.
const MAX_TREES: usize = 500;

/// `x` or `:xray`: how objects relate, as a tree (or a forest), from a
/// snapshot fetched on open, on `r` and when a child app is opened.
#[derive(Debug)]
pub struct XrayView {
    pub id: ViewId,
    pub root: XrayRoot,
    /// What the trees are built from, as fetched.
    pub objects: Objects,
    /// `can't list rollouts: forbidden`: shown above the trees.
    pub notes: Vec<String>,
    /// The namespaces fetched (`None`: all of them).
    pub fetched: BTreeSet<Option<String>>,
    /// Child apps opened with `space`: fetched again on `r`.
    pub apps: Vec<ObjectRef>,
    /// The notes, then the trees.
    pub roots: Vec<Node>,
    /// The lines shown, as the filter and faults leave them.
    pub lines: Vec<Flat>,
    pub selected: usize,
    /// First line shown.
    pub top: usize,
    /// Lines that fit, from the last frame.
    pub height: usize,
    /// `/`: only matching nodes and their ancestors.
    pub filter: String,
    /// `ctrl-z`: only unhealthy nodes and their ancestors.
    pub faults: bool,
    /// A fetch is on its way; the old trees stay until it arrives.
    pub loading: bool,
    /// Why the last fetch failed; the trees are cleared with it.
    pub error: Option<String>,
    /// Folded or not, by node identity (the labels from its root down), so
    /// a rebuild keeps what the user folded.
    folds: HashMap<Vec<String>, bool>,
}

impl XrayView {
    pub fn new(id: ViewId, root: XrayRoot) -> Self {
        Self {
            id,
            root,
            objects: Objects::default(),
            notes: Vec::new(),
            fetched: BTreeSet::new(),
            apps: Vec::new(),
            roots: Vec::new(),
            lines: Vec::new(),
            selected: 0,
            top: 0,
            height: 20,
            filter: String::new(),
            faults: false,
            loading: true,
            error: None,
            folds: HashMap::new(),
        }
    }

    /// "web › xray"; a forest "rollouts(apps) › xray".
    pub fn title(&self) -> String {
        match &self.root {
            XrayRoot::Object(r) => format!("{} › xray", r.name),
            XrayRoot::Forest { kind, namespace } => {
                format!("{}({}) › xray", kind.plural, namespace.as_deref().unwrap_or("all"))
            }
        }
    }

    /// A fetch arrived: it replaces what was fetched, or (`merge`, a child
    /// app opened) adds to it. The trees are built again, keeping folds and
    /// the selected node.
    pub fn gathered(&mut self, g: Gathered, merge: bool) {
        self.loading = false;
        self.error = None;
        if merge {
            self.objects.merge(g.objects);
            for n in g.notes {
                if !self.notes.contains(&n) {
                    self.notes.push(n);
                }
            }
            self.fetched.extend(g.namespaces);
        } else {
            self.objects = g.objects;
            self.notes = g.notes;
            self.fetched = g.namespaces;
        }
        self.rebuild();
    }

    /// The fetch failed: its error replaces the trees.
    pub fn failed(&mut self, error: String) {
        self.loading = false;
        self.roots.clear();
        self.lines.clear();
        self.error = Some(error);
    }

    fn rebuild(&mut self) {
        let keep = self.selected_identity();
        let mut roots: Vec<Node> = self.notes.iter().map(|n| Node { health: Health::Warn, ..Node::note(n) }).collect();
        let trees = match &self.root {
            XrayRoot::Object(r) => vec![xray::down(r, &self.objects)],
            XrayRoot::Forest { kind, namespace } => {
                let mut trees = xray::forest(kind, namespace.as_deref(), &self.objects);
                if trees.is_empty() {
                    trees.push(Node::note(format!(
                        "no {} in {}",
                        kind.plural,
                        namespace.as_deref().unwrap_or("any namespace")
                    )));
                }
                if trees.len() > MAX_TREES {
                    let more = trees.len() - MAX_TREES;
                    trees.truncate(MAX_TREES);
                    trees.push(Node::more(more));
                }
                trees
            }
        };
        roots.extend(trees);
        fn apply(nodes: &mut [Node], above: &mut Vec<String>, folds: &HashMap<Vec<String>, bool>) {
            for n in nodes {
                above.push(n.label.clone());
                if let Some(folded) = folds.get(above.as_slice()) {
                    n.collapsed = *folded;
                }
                apply(&mut n.children, above, folds);
                above.pop();
            }
        }
        apply(&mut roots, &mut Vec::new(), &self.folds);
        self.roots = roots;
        self.reflatten();
        if let Some(keep) = keep
            && let Some(i) = self.lines.iter().position(|l| self.identity(&l.node_path) == keep)
        {
            self.selected = i;
        }
    }

    /// The lines again, after a fold, the filter or faults changed.
    fn reflatten(&mut self) {
        self.lines = xray::flatten(&self.roots, &self.filter, self.faults);
        self.move_by(0);
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_owned();
        self.selected = 0;
        self.reflatten();
    }

    pub fn set_faults(&mut self, on: bool) {
        self.faults = on;
        self.selected = 0;
        self.reflatten();
    }

    /// The labels from the root down to the node at `path`.
    fn identity(&self, path: &[usize]) -> Vec<String> {
        (1..=path.len()).filter_map(|i| xray::node(&self.roots, &path[..i]).map(|n| n.label.clone())).collect()
    }

    fn selected_identity(&self) -> Option<Vec<String>> {
        self.lines.get(self.selected).map(|l| self.identity(&l.node_path))
    }

    /// The node under the cursor and its path.
    pub fn selected_node(&self) -> Option<(&Node, &[usize])> {
        let line = self.lines.get(self.selected)?;
        Some((xray::node(&self.roots, &line.node_path)?, &line.node_path))
    }

    /// Folds or unfolds the selected node (one with children, or a child
    /// app, whose children may still have to be fetched). A child app
    /// opened for the first time is returned: its resources are fetched.
    pub fn toggle(&mut self) -> Option<ObjectRef> {
        let (node, path) = self.selected_node()?;
        let child_app = match &node.kind {
            NodeKind::Object(r)
                if path.len() > 1 && r.kind.is("argoproj.io", "applications") && !self.under_remote_app(path) =>
            {
                Some(r.clone())
            }
            _ => None,
        };
        if node.children.is_empty() && child_app.is_none() {
            return None;
        }
        let path = path.to_vec();
        xray::toggle(&mut self.roots, &path);
        let folded = xray::node(&self.roots, &path).is_some_and(|n| n.collapsed);
        self.folds.insert(self.identity(&path), folded);
        self.reflatten();
        child_app.filter(|app| !folded && !self.apps.contains(app))
    }

    /// Whether the node at `path` is under an app on another cluster: the
    /// objects of the same names here are not its.
    pub fn under_remote_app(&self, path: &[usize]) -> bool {
        (1..path.len()).any(|i| {
            let Some(NodeKind::Object(r)) = xray::node(&self.roots, &path[..i]).map(|n| &n.kind) else { return false };
            r.kind.is("argoproj.io", "applications")
                && self.objects.list("argoproj.io", "Application").iter().any(|a| {
                    a.metadata.name.as_deref() == Some(r.name.as_str())
                        && a.metadata.namespace == r.namespace
                        && argo::remote_cluster(a).is_some()
                })
        })
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.lines.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }

    pub fn page(&self) -> isize {
        self.height.max(1) as isize
    }
}

// A stack of a few views: boxing tables would cost more indirection than
// the size difference costs memory.
#[allow(clippy::large_enum_variant)]
pub enum View {
    Table(TableView),
    Text(TextView),
    Logs(LogView),
    Explain(ExplainView),
    Xray(XrayView),
    Pulses(PulsesView),
}

impl View {
    pub fn id(&self) -> ViewId {
        match self {
            View::Table(t) => t.id,
            View::Text(t) => t.id,
            View::Logs(l) => l.id,
            View::Explain(e) => e.id,
            View::Xray(x) => x.id,
            View::Pulses(p) => p.id,
        }
    }

    pub fn title(&self) -> String {
        match self {
            View::Table(t) => t.title(),
            View::Text(t) => t.title(),
            View::Logs(l) => l.title(),
            View::Explain(e) => e.title(),
            View::Xray(x) => x.title(),
            View::Pulses(p) => p.title(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[&str], height: usize) -> TextView {
        TextView {
            id: 1,
            target: ObjectRef {
                kind: crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone(),
                namespace: Some("shop".into()),
                name: "c".into(),
            },
            app: None,
            what: TextKind::Describe,
            lines: lines.iter().map(|s| s.to_string()).collect(),
            loading: false,
            error: None,
            top: 0,
            height,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: None,
        }
    }

    #[test]
    fn search_finds_and_cycles_matches() {
        let lines: Vec<String> =
            (0..100).map(|i| if i % 30 == 0 { format!("hit {i}") } else { format!("line {i}") }).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut t = text(&refs, 10);
        t.set_search("HIT");
        assert_eq!(t.search.as_ref().unwrap().matches, vec![0, 30, 60, 90]);
        t.jump(1);
        assert!(t.top <= 30 && 30 < t.top + 10, "match 30 visible, top {}", t.top);
        t.jump(-1);
        t.jump(-1);
        assert_eq!(t.search.as_ref().unwrap().current, 3, "wraps around");
        t.set_search("");
        assert!(t.search.is_none());
    }

    #[test]
    fn scroll_is_clamped() {
        let mut t = text(&["a"; 30], 10);
        t.scroll(100);
        assert_eq!(t.top, 20);
        t.scroll(-100);
        assert_eq!(t.top, 0);
    }

    #[test]
    fn log_lines_are_capped_and_timestamps_stripped() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.push((0..LOG_LINES + 5).map(|i| format!("2026-01-01T00:00:00.123456789Z line {i}")).collect());
        assert_eq!(l.lines.len(), LOG_LINES);
        assert_eq!(LogView::message(&l.lines[0]), "line 5");
        assert_eq!(LogView::message("no timestamp here"), "no timestamp here");
        l.filter = Filter::new("line 9999$");
        assert_eq!(l.lines.iter().filter(|x| l.visible(x)).count(), 1);
    }

    #[test]
    fn log_marker_is_not_filtered_out() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.filter = Filter::new("nothing matches this");
        l.push(vec!["2026-01-01T00:00:00.123456789Z a line".into(), LogView::MARK.into()]);
        let shown: Vec<_> = l.lines.iter().filter(|x| l.visible(x)).collect();
        assert_eq!(shown.len(), 1);
        assert!(LogView::is_mark(shown[0]));
    }

    #[test]
    fn severity_matches_whole_words_in_any_case() {
        for line in [
            "WARN disk almost full",
            "level=warning msg=slow",
            "Error: connection refused",
            "[err] boom",
            "FATAL out of memory",
            "goroutine panic: nil map",
            "java.lang.NullPointerException thrown: exception in thread",
            "CRITICAL: down",
            "crit: down",
            "E0101 error_code=5 failed: error",
        ] {
            assert!(is_severe(line), "{line}");
        }
        for line in ["terror in the night", "errand boy", "warned nobody", "errors", "info: all good", "", "{"] {
            assert!(!is_severe(line), "{line}");
        }
    }

    #[test]
    fn severity_reads_a_json_level_field() {
        assert!(is_severe(r#"{"level":"error","msg":"x"}"#));
        assert!(is_severe(r#"  {"severity":"WARNING","msg":"x"}"#));
        assert!(is_severe(r#"{"ts":1,"lvl":"crit"}"#));
        assert!(!is_severe(r#"{"level":"info","msg":"no error here"}"#), "the level decides");
        assert!(!is_severe(r#"{"level":"debug"}"#));
        assert!(is_severe(r#"{"msg":"an error, no level"}"#), "words, without a level");
        assert!(is_severe(r#"{"level":"error" truncated"#), "not JSON: words");
        assert!(!is_severe(r#"{"nested":{"level":"error"},"level":"info"}"#), "top-level only");
    }

    #[test]
    fn a_logfmt_level_decides_like_a_json_one() {
        let info = r#"level=info msg="Database locked" error="database is locked""#;
        assert!(!is_severe(info) && !is_error(info), "the level decides");
        assert!(is_severe("ts=1 level=warn msg=slow") && !is_error("ts=1 level=warn msg=slow"));
        assert!(is_error(r#"time=x level="ERROR" msg=boom"#));
        assert!(is_error("lvl=fatal msg=x") && is_error("severity=Critical msg=x"));
        assert!(!is_severe("lvl=debug msg=x error=1"));
        assert!(!is_severe(r#"level=info msg="saw level=error here""#), "the first key counts, quotes hide the rest");
        assert!(is_severe(r#"msg="a level=info b" level=warn"#), "a quoted value is not a key");
        assert!(is_error("msg=an error occurred"), "no level key: words");
        assert!(is_error("level= error"), "empty level value: words");
        assert!(is_error("ERROR connection refused level=5"), "not a level name: words");
        assert!(is_error(r#"{"level":"5","msg":"an error"}"#), "a JSON value that is no level name: words");
        assert!(is_severe("loglevel=info warn"), "only the exact keys decide");
    }

    #[test]
    fn pretty_json_reads_levels_messages_and_fields() {
        let p = PrettyJson::parse(r#"{"level":"error","msg":"boom","user":"a","n":3}"#).unwrap();
        assert_eq!((p.level.clone(), p.body.as_str()), (Some(("ERROR".into(), Severity::Error)), "boom user=a n=3"));
        for key in ["level", "lvl", "severity"] {
            let p = PrettyJson::parse(&format!(r#"{{"{key}":"warn","message":"m"}}"#)).unwrap();
            assert_eq!(p.level, Some(("WARN".into(), Severity::Warn)), "{key}");
            assert_eq!(p.body, "m");
        }
        let p = PrettyJson::parse(r#"{"level":"info","msg":"error budget"}"#).unwrap();
        assert_eq!(p.level.unwrap().1, Severity::Other, "the colour follows `!`");
        let p = PrettyJson::parse(r#"{"ts":"t","time":1,"msg":"x"}"#).unwrap();
        assert_eq!((p.ts.as_deref(), p.body.as_str()), (Some("t"), "x time=1"));
        for raw in ["[1]", "{", "{}", "\"s\"", "{\"a\":1} trailing"] {
            assert!(PrettyJson::parse(raw).is_none(), "{raw}");
        }
        let p = PrettyJson::parse("{\"msg\":\"a\\nb\"}").unwrap();
        assert_eq!(p.body, "a\\nb", "newlines stay on one line");
        let p = PrettyJson::parse("{\"z\":1,\"msg\":\"m\",\"a\\n\":{\"y\": [1, 2],\"b\":\"x y\"}}").unwrap();
        assert_eq!(p.body, "m z=1 a\\n={\"y\":[1,2],\"b\":\"x y\"}", "source order, keys on one line, nested compact");
    }

    #[test]
    fn pretty_json_is_cached_per_line_and_dropped_with_trimmed_lines() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.push(vec![r#"{"msg":"a"}"#.into(), "plain".into()]);
        assert!(l.pretty(0, &l.lines[0]).is_none(), "off");
        l.json = true;
        let first = l.pretty(0, &l.lines[0]).unwrap();
        assert!(std::rc::Rc::ptr_eq(&first, &l.pretty(0, &l.lines[0]).unwrap()), "parsed once");
        assert!(l.pretty(1, &l.lines[1]).is_none());
        assert_eq!(l.pretty.borrow().len(), 1, "only lines starting with {{ are cached");
        l.push((0..LOG_LINES).map(|i| format!(r#"{{"msg":"{i}"}}"#)).collect());
        assert!(l.pretty.borrow().is_empty(), "indexes moved");
        assert_eq!(l.pretty(0, &l.lines[0]).unwrap().body, "0");
    }

    #[test]
    fn errors_leave_warnings_out() {
        for line in ["level=fatal msg=x", "ERROR boom", "panic: x", r#"{"level":"error"}"#, "crit: down"] {
            assert!(is_error(line), "{line}");
        }
        for line in ["WARN slow", "level=warning", r#"{"level":"warn","msg":"error soon"}"#, "info"] {
            assert!(!is_error(line), "{line}");
        }
    }

    #[test]
    fn severity_ignores_the_timestamp_prefix() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.severe = true;
        l.push(vec![
            "2026-01-01T00:00:00.123456789Z {\"level\":\"error\"}".into(),
            "2026-01-01T00:00:01.123456789Z WARN slow".into(),
            "2026-01-01T00:00:02.123456789Z fine".into(),
            LogView::MARK.into(),
        ]);
        assert_eq!(l.lines.iter().filter(|x| l.visible(x)).count(), 3, "two lines and the marker");
    }

    #[test]
    fn window_labels() {
        assert_eq!(LogView::window_label(60), "1m");
        assert_eq!(LogView::window_label(300), "5m");
        assert_eq!(LogView::window_label(3600), "1h");
        assert_eq!(LogView::window_label(6 * 3600), "6h");
        assert_eq!(LogView::window_mark(300), "\u{1}last 5m");
        assert!(LogView::is_mark(&LogView::window_mark(300)));
        assert_eq!(LogView::mark_text(&LogView::window_mark(300)), Some("last 5m"));
        assert_eq!(LogView::mark_text(LogView::MARK), Some("reconnected"));
    }

    #[test]
    fn new_lines_survive_the_cap() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.push((0..LOG_LINES).map(|i| format!("l{i}")).collect());
        l.top = 500;
        l.pause();
        l.push((0..7).map(|i| format!("new{i}")).collect());
        assert_eq!(l.lines.len(), LOG_LINES);
        assert_eq!(l.new_lines(), 7);
        assert_eq!(l.top, 493, "the same line stays first");
    }

    #[test]
    fn the_cap_moves_top_by_the_lines_the_filter_showed() {
        let mut l = LogView::new(1, LogTarget { namespace: "shop".into(), pod: "p".into(), container: None }, false);
        l.filter = Filter::new("keep");
        l.push((0..LOG_LINES).map(|i| if i % 2 == 0 { format!("keep {i}") } else { format!("drop {i}") }).collect());
        l.top = 100;
        l.pause();
        let first = |l: &LogView| l.lines.iter().filter(|x| l.visible(x)).nth(l.top).cloned();
        assert_eq!(first(&l).as_deref(), Some("keep 200"));
        l.push((0..10).map(|i| format!("drop new {i}")).collect());
        assert_eq!(first(&l).as_deref(), Some("keep 200"), "top {}", l.top);
        assert_eq!(l.new_lines(), 0);
    }

    fn all(containers: &[&str]) -> LogView {
        let target = LogTarget { namespace: "shop".into(), pod: "p".into(), container: None };
        LogView::all(1, target, containers.iter().map(|c| c.to_string()).collect())
    }

    /// Line `i` of a run, a second apart from 2026-01-01T00:00:00Z.
    fn at(i: usize, what: &str) -> String {
        format!("2026-01-01T{:02}:{:02}:{:02}.000000000Z {what} {i}", i / 3600, i / 60 % 60, i % 60)
    }

    #[test]
    fn the_cap_is_shared_and_drops_the_oldest_lines_whichever_container() {
        let mut l = all(&["a", "b", "c", "d", "e"]);
        // Five containers, each with a backlog of 3000 lines interleaved in
        // time; the last to arrive holds the oldest lines.
        for source in (0..5u8).rev() {
            let lines = (0..3000).map(|i| at(i * 5 + source as usize, "x")).collect();
            l.push_from(source, lines);
        }
        assert_eq!(l.lines.len(), LOG_LINES);
        let first = l.lines.iter().map(|x| LogView::message(x).to_owned()).take(5).collect::<Vec<_>>();
        assert_eq!(first, ["x 5000", "x 5001", "x 5002", "x 5003", "x 5004"], "the newest 10k of the 15k");
        assert!(l.lines.iter().zip(l.lines.iter().skip(1)).all(|(a, b)| a.text < b.text), "in time order");
        let sources: Vec<_> = l.lines.iter().take(5).map(|x| x.source).collect();
        assert_eq!(sources, [Some(0), Some(1), Some(2), Some(3), Some(4)]);
    }

    #[test]
    fn kubelet_timestamps_order_with_their_trailing_zeros_trimmed() {
        let mut l = all(&["a", "b"]);
        l.push_from(0, vec!["2026-01-01T00:00:01.5Z half".into(), "2026-01-01T00:00:02Z two".into()]);
        l.push_from(1, vec!["2026-01-01T00:00:01Z one".into(), "2026-01-01T00:00:01.25Z quarter".into()]);
        let order: Vec<_> = l.lines.iter().map(|x| LogView::message(x)).collect();
        assert_eq!(order, ["one", "quarter", "half", "two"]);
    }

    #[test]
    fn a_line_never_merges_above_a_marker() {
        let mut l = all(&["a", "b"]);
        l.push_from(0, vec![at(10, "a")]);
        l.mark_from(Some(0), LogView::MARK);
        l.push_from(1, vec![at(5, "b")]);
        let order: Vec<_> = l.lines.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(order, [at(10, "a").as_str(), LogView::MARK, at(5, "b").as_str()]);
    }
}
