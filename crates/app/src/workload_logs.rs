//! `l` on a workload or a Service: the logs of all its pods in one view, each
//! line marked with its pod, and in an Argo Rollout with the pod's role. Pods
//! join and leave while the view is open.

use std::collections::{HashMap, HashSet};

use model::feed::{LogEvent, LogPod, LogRequest, ObjectRef};
use model::logs::{LogBuffer, LogOnly, LogPodRef};

use crate::{App, Effect, Id, LogView, View};

/// Most containers followed at once: each is a connection of its own.
const MAX_STREAMS: usize = 20;
/// Lines each starts with, so that all of them fit the buffer.
const TAIL: i64 = 400;

/// Ticks left for the pods' first lines to come.
const HOLD: u64 = 2;
/// The most of a pod's and of a container's name a line starts with.
const NAME: usize = 16;
const CONTAINER: usize = 12;

/// The workload whose pods a log view shows.
#[derive(Debug, Clone)]
pub struct Workload {
    object: ObjectRef,
    /// The stream that says which pods there are.
    watch: Id,
    /// The pods followed, the oldest first.
    pods: Vec<Followed>,
    /// How many pods there are.
    total: usize,
    /// Every pod followed so far, in turn: each keeps its colour.
    seen: Vec<String>,
    /// The last line's time of each container left out for newer pods, not to
    /// show its lines twice when it is back.
    left_at: HashMap<(String, String), String>,
    /// The pods that can't start, by uid, with each reason told already: it
    /// goes back and forth between a few.
    stuck: HashSet<(String, String)>,
    /// Those to tell of at this tick: before the first lines of the others
    /// they would be off the screen at once.
    held: Option<(u64, Vec<(LogPod, String)>)>,
    /// How wide the marks in front of the lines are now.
    pub mark_width: usize,
}

#[derive(Debug, Clone)]
struct Followed {
    pod: LogPod,
    /// The last part of its name: `7tq9b`, `…-0`.
    short: String,
    streams: Vec<(Id, String)>,
    ended: Vec<Id>,
    /// Troubles told already: a stream says why again each time it retries.
    told: Vec<String>,
    /// The time of each container's last line.
    last: HashMap<String, String>,
    /// The pod is gone; its streams have what it said last.
    leaving: bool,
}

impl Followed {
    fn new(pod: LogPod, others: &[Followed]) -> Followed {
        let last = pod.name.rsplit('-').next().unwrap_or(&pod.name);
        // An ordinal alone would say little.
        let short = if last.len() < 4 { format!("…-{last}") } else { last.to_string() };
        let taken =
            last == pod.name || others.iter().any(|o| o.short == short && o.pod.name != pod.name);
        let short = if taken { end_of(&pod.name, NAME) } else { short };
        Followed {
            pod,
            short,
            streams: vec![],
            ended: vec![],
            told: vec![],
            last: HashMap::new(),
            leaving: false,
        }
    }

    /// `canary 7tq9b`.
    fn label(&self) -> String {
        match &self.pod.role {
            Some(role) => format!("{role} {}", self.short),
            None => self.short.clone(),
        }
    }

    /// What its lines start with: the container too when it has several.
    fn mark(&self, container: &str) -> String {
        if self.pod.containers.len() > 1 {
            format!("{}/{}", self.label(), model::columns::cut(container, CONTAINER))
        } else {
            self.label()
        }
    }

    fn of(&self) -> LogPodRef {
        LogPodRef { name: self.pod.name.clone(), role: self.pod.role.clone() }
    }
}

/// The end of a long name, where names of a kind differ.
fn end_of(name: &str, most: usize) -> String {
    let len = name.chars().count();
    if len <= most {
        return name.to_string();
    }
    let end: String = name.chars().skip(len + 1 - most).collect();
    format!("…{end}")
}

impl Workload {
    fn new(object: ObjectRef, watch: Id) -> Workload {
        Workload {
            object,
            watch,
            pods: vec![],
            total: 0,
            seen: vec![],
            left_at: HashMap::new(),
            stuck: HashSet::new(),
            held: None,
            mark_width: 0,
        }
    }

    fn present(&self) -> impl Iterator<Item = &Followed> {
        self.pods.iter().filter(|p| !p.leaving)
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn followed(&self) -> usize {
        self.present().count()
    }

    /// Which pods there are, asked of another cluster.
    pub(crate) fn ask_again(&self) -> [Effect; 2] {
        let object = self.object.clone();
        [Effect::Stop(self.watch), Effect::LogPods { id: self.watch, object }]
    }

    pub(crate) fn watch_id(&self) -> Id {
        self.watch
    }

    pub(crate) fn stream_ids(&self) -> impl Iterator<Item = Id> {
        self.pods.iter().flat_map(|p| p.streams.iter().map(|(id, _)| *id))
    }

    fn widest_mark(&self) -> usize {
        let marks = self.pods.iter().flat_map(|p| p.pod.containers.iter().map(|c| p.mark(c)));
        marks.map(|m| m.chars().count()).max().unwrap_or(0)
    }

    /// Which colour a pod's lines have: by role where there are roles, so
    /// that a canary stands out from the stable pods.
    pub fn colour(&self, pod: &LogPodRef) -> usize {
        match pod.role.as_deref() {
            Some(role) => role_order(role),
            None => self.seen.iter().position(|s| *s == pod.name).unwrap_or(0),
        }
    }

    /// What `c` goes through after all of them: each role when there are
    /// several, then each pod when there are.
    fn choices(&self) -> Vec<LogOnly> {
        let mut roles: Vec<&String> = self.present().filter_map(|p| p.pod.role.as_ref()).collect();
        roles.sort_by_key(|r| role_order(r));
        roles.dedup();
        let mut choices = Vec::new();
        if roles.len() > 1 {
            choices.extend(roles.iter().map(|r| LogOnly::Role(r.to_string())));
        }
        if self.has_choices() {
            let mut pods: Vec<&Followed> = self.present().collect();
            pods.sort_by_key(|p| (p.pod.role.as_deref().map_or(0, role_order), p.pod.name.clone()));
            choices.extend(pods.iter().map(|p| LogOnly::Pod(p.pod.name.clone())));
        }
        choices
    }

    pub(crate) fn has_choices(&self) -> bool {
        self.followed() > 1
    }

    fn tell_stuck(&self, buffer: &mut LogBuffer, pod: LogPod, why: &str) {
        let p = Followed::new(pod, &self.pods);
        buffer.push_note_of(Some(&p.of()), &format!("{}: {why}", p.label()));
    }

    /// Every container followed has stopped for good.
    fn ended(&self) -> bool {
        !self.pods.is_empty()
            && self.pods.iter().all(|p| {
                p.pod.started.len() == p.pod.containers.len() && p.ended.len() == p.streams.len()
            })
    }

    /// The pods to follow: those whose containers fit the limit, and always
    /// one. The newest first, but of each role in turn: many canaries don't
    /// leave out every stable pod they are compared with. One that hasn't
    /// started has nothing to show, and takes no place from one that runs.
    fn pick(mut pods: Vec<LogPod>) -> Vec<LogPod> {
        let newest =
            |a: &LogPod, b: &LogPod| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name));
        pods.retain(|p| !p.started.is_empty());
        pods.sort_by(newest);
        let mut turns: HashMap<Option<String>, usize> = HashMap::new();
        pods.sort_by_cached_key(|p| {
            let turn = turns.entry(p.role.clone()).or_default();
            *turn += 1;
            *turn
        });
        let mut streams = 0;
        let mut picked: Vec<LogPod> = Vec::new();
        for pod in pods {
            streams += pod.containers.len().max(1);
            if streams > MAX_STREAMS && !picked.is_empty() {
                break;
            }
            picked.push(pod);
        }
        picked.sort_by(|a, b| newest(b, a));
        picked
    }
}

fn role_order(role: &str) -> usize {
    match role {
        "stable" | "active" => 0,
        "canary" | "preview" => 1,
        _ => 2,
    }
}

impl LogView {
    /// `web:all`, `web:canary`, `web:7tq9b`: what the title names.
    pub fn shown(&self) -> String {
        let pods = self.workload.as_ref().map(|w| w.pods.as_slice()).unwrap_or_default();
        match self.buffer.only() {
            Some(LogOnly::Role(role)) => role.clone(),
            Some(LogOnly::Pod(name)) => pods
                .iter()
                .find(|p| p.pod.name == *name)
                .map_or_else(|| name.clone(), Followed::label),
            None if self.all || self.workload.is_some() => "all".into(),
            None => self.container.clone(),
        }
    }

    /// `c`: all, then each role, then each pod, then all again.
    pub(crate) fn next_only(&mut self) {
        let Some(workload) = &self.workload else { return };
        let choices = workload.choices();
        let next = match self.buffer.only() {
            None => 0,
            // One that went meanwhile: from the start.
            Some(only) => choices.iter().position(|c| c == only).map_or(choices.len(), |i| i + 1),
        };
        self.buffer.set_only(choices.get(next).cloned());
        self.follow = true;
    }

    /// Opens what isn't followed yet of the pods there are.
    fn follow_started(&mut self, next_id: &mut Id) -> Vec<Effect> {
        let since_seconds = self.since.map(|(secs, _)| secs);
        let Some(workload) = &mut self.workload else { return vec![] };
        let mut effects = Vec::new();
        for p in workload.pods.iter_mut().filter(|p| !p.leaving) {
            for container in &p.pod.started {
                if p.streams.iter().any(|(_, c)| c == container) {
                    continue;
                }
                *next_id += 1;
                p.streams.push((*next_id, container.clone()));
                let request = LogRequest {
                    namespace: self.namespace.clone(),
                    pod: p.pod.name.clone(),
                    container: Some(container.clone()),
                    follow: true,
                    previous: false,
                    tail: Some(TAIL),
                    since_seconds,
                };
                effects.push(Effect::Logs { id: *next_id, request });
            }
        }
        self.ended = workload.ended();
        effects
    }

    /// The same pods from the start, after the time window changed.
    pub(crate) fn restart_workload(&mut self, next_id: &mut Id) -> Vec<Effect> {
        let Some(workload) = &mut self.workload else { return vec![] };
        let mut effects: Vec<Effect> = workload.stream_ids().map(Effect::Stop).collect();
        for p in &mut workload.pods {
            p.streams.clear();
            p.ended.clear();
            p.told.clear();
            p.last.clear();
        }
        workload.pods.retain(|p| !p.leaving);
        workload.left_at.clear();
        self.buffer.clear();
        self.loaded.clear();
        (self.stale, self.follow) = (None, true);
        effects.extend(self.follow_started(next_id));
        effects
    }

    /// The pods there are now: new ones join, gone ones leave.
    fn set_pods(&mut self, pods: Vec<LogPod>, next_id: &mut Id) -> Vec<Effect> {
        self.stale = None;
        let Some(workload) = &mut self.workload else { return vec![] };
        let first = workload.seen.is_empty();
        workload.total = pods.len();
        let exists: Vec<(String, String)> =
            pods.iter().map(|p| (p.uid.clone(), p.name.clone())).collect();
        let stuck: Vec<(LogPod, String)> =
            pods.iter().filter_map(|p| Some((p.clone(), p.waiting.clone()?))).collect();
        let picked = Workload::pick(pods);
        let mut effects = Vec::new();
        let buffer = &mut self.buffer;
        let left_at = &mut workload.left_at;
        workload.pods.retain_mut(|p| {
            if p.leaving || picked.iter().any(|n| n.uid == p.pod.uid && n.name == p.pod.name) {
                return true;
            }
            if exists.contains(&(p.pod.uid.clone(), p.pod.name.clone())) {
                effects.extend(p.streams.iter().map(|(id, _)| Effect::Stop(*id)));
                for (container, at) in p.last.drain() {
                    left_at.insert((p.pod.name.clone(), container), at);
                }
                let text = format!("{} left out for newer pods", p.label());
                buffer.push_note_of(Some(&p.of()), &text);
                return false;
            }
            // Its streams end by themselves, with the last it said.
            p.leaving = p.ended.len() < p.streams.len();
            if !p.leaving {
                buffer.push_note_of(Some(&p.of()), &format!("{} gone", p.label()));
            }
            p.leaving
        });
        for pod in picked {
            let same = |p: &&mut Followed| p.pod.uid == pod.uid && p.pod.name == pod.name;
            let known = workload.pods.iter_mut().find(same);
            match known {
                Some(p) => {
                    let before = p.label();
                    // The first it is told of needs no telling.
                    let role = p.pod.role.is_some() && pod.role != p.pod.role;
                    p.pod = pod;
                    if role && let Some(now) = &p.pod.role {
                        buffer.push_note_of(Some(&p.of()), &format!("{before} is now {now}"));
                    }
                }
                None => {
                    let p = Followed::new(pod, &workload.pods);
                    if !first && !left_at.keys().any(|(name, _)| *name == p.pod.name) {
                        buffer.push_note_of(Some(&p.of()), &format!("{} joined", p.label()));
                    }
                    if !workload.seen.contains(&p.pod.name) {
                        workload.seen.push(p.pod.name.clone());
                    }
                    workload.pods.push(p);
                }
            }
        }
        for (pod, why) in stuck {
            if !workload.stuck.insert((pod.uid.clone(), why.clone())) {
                continue;
            }
            match &mut workload.held {
                Some((_, held)) if !workload.pods.is_empty() => held.push((pod, why)),
                _ => workload.tell_stuck(buffer, pod, &why),
            }
        }
        workload.mark_width = workload.widest_mark();
        effects.extend(self.follow_started(next_id));
        effects
    }

    /// Tells of the pods held back until the first lines were in.
    fn tell_held(&mut self, tick: u64) {
        let Some(workload) = &mut self.workload else { return };
        if let Some((_, held)) = workload.held.take_if(|(at, _)| *at <= tick) {
            for (pod, why) in held {
                workload.tell_stuck(&mut self.buffer, pod, &why);
            }
        }
    }

    /// An event of one of the pods' streams.
    fn pod_event(&mut self, id: Id, event: LogEvent) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(workload) = &mut self.workload else { return effects };
        let of = |p: &&mut Followed| p.streams.iter().any(|(s, _)| *s == id);
        let Some(p) = workload.pods.iter_mut().find(of) else { return effects };
        let container = p.streams.iter().find(|(s, _)| *s == id).map(|(_, c)| c.clone());
        let container = container.unwrap_or_default();
        let mark = p.mark(&container);
        let pod = p.of();
        match event {
            LogEvent::Lines(lines) => {
                let dropped = self.buffer.shown_dropped();
                let at = |line: &str| line.split(' ').next().unwrap_or_default().to_string();
                let before = workload.left_at.get(&(pod.name.clone(), container.clone()));
                for line in lines.iter().filter(|l| before.is_none_or(|b| at(l) > *b)) {
                    self.buffer.push_pod(&mark, &pod, line);
                }
                if let Some(line) = lines.last() {
                    p.last.insert(container, at(line));
                }
                p.told.clear();
                // Each one's first lines go in time order with the rest.
                if !self.loaded.contains(&id) {
                    self.loaded.push(id);
                    self.buffer.sort_by_time();
                }
                self.scroll =
                    self.scroll.saturating_sub(self.buffer.shown_dropped().saturating_sub(dropped));
            }
            // Gone, so it can't be asked again.
            LogEvent::Stale(_) | LogEvent::Ended if p.leaving => {
                p.ended.push(id);
                effects.push(Effect::Stop(id));
                if p.streams.iter().all(|(s, _)| p.ended.contains(s)) {
                    self.buffer.push_note_of(Some(&pod), &format!("{} gone", p.label()));
                    workload.pods.retain(|p| p.pod.name != pod.name || !p.leaving);
                    workload.mark_width = workload.widest_mark();
                }
            }
            // One pod's trouble is not the view's.
            LogEvent::Stale(why) if !p.told.contains(&why) => {
                self.buffer.push_note_of(Some(&pod), &format!("{mark}: {why}"));
                p.told.push(why);
            }
            LogEvent::Stale(_) => {}
            LogEvent::Note(text) => {
                self.buffer.push_note_of(Some(&pod), &format!("{mark}: {text}"));
            }
            LogEvent::Ended => {
                if !p.ended.contains(&id) {
                    p.ended.push(id);
                }
                self.ended = workload.ended();
            }
        }
        effects
    }
}

/// Logs asked for, until the workload's pods are known.
#[derive(Debug)]
pub(crate) struct AskedLogs {
    id: Id,
    object: ObjectRef,
    /// The views open then.
    from: Vec<String>,
}

impl App {
    /// Once a second.
    pub(crate) fn workload_tick(&mut self) {
        for view in &mut self.stack {
            if let View::Logs(l) = view {
                l.tell_held(self.ticks);
            }
        }
    }

    /// `l` on a workload or a Service: asks which pods it has.
    pub(crate) fn ask_workload_logs(&mut self, object: ObjectRef) -> Vec<Effect> {
        let id = self.next_id();
        // Asked again before the first answer came: only the last counts.
        let asked = AskedLogs { id, object: object.clone(), from: self.crumbs() };
        let before = self.pending_workload.replace(asked);
        let mut effects: Vec<Effect> = before.map(|a| Effect::Stop(a.id)).into_iter().collect();
        effects.push(Effect::LogPods { id, object });
        effects
    }

    pub(crate) fn log_pods_event(
        &mut self,
        id: Id,
        result: Result<Vec<LogPod>, String>,
    ) -> Vec<Effect> {
        if let Some(asked) = self.pending_workload.take_if(|asked| asked.id == id) {
            // Somewhere else by now: not on top of that.
            if asked.from != self.crumbs() {
                return vec![Effect::Stop(id)];
            }
            let object = asked.object;
            let name = object.name.clone();
            return match result {
                Ok(pods) if pods.is_empty() => {
                    self.flash_warn(format!("{name} has no pods"));
                    vec![Effect::Stop(id)]
                }
                Ok(pods) => {
                    let namespace = object.namespace.clone().unwrap_or_default();
                    let mut view = LogView::new(namespace, name);
                    let mut workload = Workload::new(object, id);
                    workload.held = Some((self.ticks + HOLD, vec![]));
                    (view.id, view.workload) = (id, Some(workload));
                    let effects = view.set_pods(pods, &mut self.next_id);
                    self.stack.push(View::Logs(view));
                    effects
                }
                Err(e) => {
                    self.flash_error(format!("pods of {name}: {e}"));
                    vec![Effect::Stop(id)]
                }
            };
        }
        let view = self.stack.iter_mut().find_map(|v| match v {
            View::Logs(l) if l.workload.as_ref().is_some_and(|w| w.watch == id) => Some(l),
            _ => None,
        });
        match (view, result) {
            (Some(view), Ok(pods)) => view.set_pods(pods, &mut self.next_id),
            // The pods followed go on; which there are is out of date.
            (Some(view), Err(e)) => {
                view.stale = Some(e);
                vec![]
            }
            // Closed before the answer.
            (None, _) => vec![],
        }
    }

    /// Handles the event when it is of a workload's pod.
    pub(crate) fn pod_log_event(&mut self, id: Id, event: &LogEvent) -> Option<Vec<Effect>> {
        let view = self.stack.iter_mut().find_map(|v| match v {
            View::Logs(l)
                if l.workload.as_ref().is_some_and(|w| w.stream_ids().any(|s| s == id)) =>
            {
                Some(l)
            }
            _ => None,
        });
        Some(view?.pod_event(id, event.clone()))
    }
}
