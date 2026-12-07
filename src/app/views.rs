//! What can be on the view stack.

use std::collections::VecDeque;

use regex::{Regex, RegexBuilder};

use super::ViewId;
use crate::cluster::LogTarget;
use crate::feed::{PodCounts, WatchHealth};
use crate::model::explain::{Finding, Group};
use crate::model::filter::Filter;
use crate::model::pod_status::LastTermination;
use crate::model::registry::ResourceKind;
use crate::model::table::TableModel;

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
}

impl TableView {
    /// "pods(shop) deployment/web", for crumbs.
    pub fn title(&self) -> String {
        match &self.parent {
            Some(p) => format!("{} {p}", self.base_title()),
            None => self.base_title(),
        }
    }

    /// "pods(shop)", "pods(all)", "nodes", "containers(shop/web-1)".
    pub fn base_title(&self) -> String {
        match (&self.mode, &self.namespace, self.kind.namespaced) {
            (TableMode::Contexts, ..) => "contexts".to_owned(),
            (TableMode::Forwards, ..) => "portforwards".to_owned(),
            (TableMode::Containers { pod }, ns, _) => format!("containers({}/{pod})", ns.as_deref().unwrap_or("")),
            (_, _, false) => self.kind.plural.clone(),
            (_, Some(ns), true) => format!("{}({ns})", self.kind.plural),
            (_, None, true) => format!("{}(all)", self.kind.plural),
        }
    }

    pub fn shows_namespace(&self) -> bool {
        self.mode == TableMode::Resource && self.kind.namespaced && self.namespace.is_none()
    }
}

/// An object, as YAML and describe need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub kind: ResourceKind,
    pub namespace: Option<String>,
    pub name: String,
}

impl ObjectRef {
    /// "secret shop/db", "node kind-control-plane".
    pub fn label(&self) -> String {
        match &self.namespace {
            Some(ns) => format!("{} {ns}/{}", self.kind.singular, self.name),
            None => format!("{} {}", self.kind.singular, self.name),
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
}

impl TextView {
    pub fn title(&self) -> String {
        let what = match self.what {
            TextKind::Yaml { reveal: false } => "yaml",
            TextKind::Yaml { reveal: true } => "yaml, decoded",
            TextKind::Describe => "describe",
            TextKind::Config => return "config".into(),
        };
        format!("{what} {}", self.target.label().split_once(' ').map_or("", |(_, n)| n))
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

pub struct LogView {
    pub id: ViewId,
    pub target: LogTarget,
    pub previous: bool,
    pub lines: VecDeque<String>,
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

    pub fn title(&self) -> String {
        let t = &self.target;
        let container = t.container.as_deref().map(|c| format!(":{c}")).unwrap_or_default();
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

    pub fn push(&mut self, lines: Vec<String>) {
        self.pushed += lines.len() as u64;
        self.lines.extend(lines);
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
        let anchor = if self.follow {
            None
        } else {
            self.lines.iter().enumerate().filter(|(_, l)| self.visible(l)).nth(self.top).map(|(i, _)| i)
        };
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
        let n = usize::try_from(self.pushed - at).unwrap_or(usize::MAX).min(self.lines.len());
        self.lines.iter().skip(self.lines.len() - n).filter(|l| !Self::is_mark(l) && self.visible(l)).count()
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

    pub fn visible(&self, line: &str) -> bool {
        if Self::is_mark(line) {
            return true;
        }
        let msg = Self::message(line);
        (!self.severe || is_severe(msg)) && self.filter.as_ref().is_none_or(|f| f.is_match(msg))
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
        let level = take(&["level", "severity", "lvl"]).map(|l| {
            let sev = if is_error(msg) {
                Severity::Error
            } else if is_severe(msg) {
                Severity::Warn
            } else {
                Severity::Other
            };
            (l.to_uppercase(), sev)
        });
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
    has_level(message, &SEVERE)
}

/// [`is_severe`], warnings left out: an error, fatal, panic…
pub fn is_error(message: &str) -> bool {
    has_level(message, &ERROR)
}

fn has_level(message: &str, words: &[&str]) -> bool {
    let word = |w: &str| words.iter().any(|x| x.eq_ignore_ascii_case(w));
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
        {
            return word(&level);
        }
    }
    message.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(word)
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
        let base = format!("explain {}/{}", self.target.kind.singular, self.target.name);
        if self.findings.is_empty() {
            return base;
        }
        let n = self.findings.iter().filter(|f| !matches!(f.group, Group::Evidence | Group::Healthy)).count();
        match n {
            0 => format!("{base} · no findings"),
            1 => format!("{base} · 1 finding"),
            n => format!("{base} · {n} findings"),
        }
    }

    pub fn selected_finding(&self) -> Option<&Finding> {
        self.findings.get(self.selected)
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

// A stack of a few views: boxing tables would cost more indirection than
// the size difference costs memory.
#[allow(clippy::large_enum_variant)]
pub enum View {
    Table(TableView),
    Text(TextView),
    Logs(LogView),
    Explain(ExplainView),
}

impl View {
    pub fn id(&self) -> ViewId {
        match self {
            View::Table(t) => t.id,
            View::Text(t) => t.id,
            View::Logs(l) => l.id,
            View::Explain(e) => e.id,
        }
    }

    pub fn title(&self) -> String {
        match self {
            View::Table(t) => t.title(),
            View::Text(t) => t.title(),
            View::Logs(l) => l.title(),
            View::Explain(e) => e.title(),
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
            what: TextKind::Describe,
            lines: lines.iter().map(|s| s.to_string()).collect(),
            loading: false,
            error: None,
            top: 0,
            height,
            wrap: false,
            search: None,
            reveal_match: false,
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
}
