//! A bounded log buffer. Each line is parsed once, as it arrives, into its
//! timestamp, its level word and its text.

use std::collections::VecDeque;

use regex::{Regex, RegexBuilder};

/// Lines kept per log view; older ones are dropped.
pub const MAX_LINES: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// The server's RFC 3339 timestamp, when it sent one.
    pub timestamp: Option<String>,
    pub text: String,
    /// Byte range of the level word in `text`.
    pub level: Option<(LogLevel, usize, usize)>,
    /// A note of ours (`— reconnected —`), not a line from the container.
    pub note: bool,
    /// What it is marked with in a view of several containers or pods.
    pub source: Option<String>,
    /// The pod it came from and its role then, in a workload's logs.
    pub pod: Option<LogPodRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPodRef {
    pub name: String,
    pub role: Option<String>,
}

/// Which of a workload's lines to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogOnly {
    Role(String),
    Pod(String),
}

impl LogOnly {
    fn keeps(&self, line: &LogLine) -> bool {
        // A note about the whole view stays.
        line.pod.as_ref().is_none_or(|p| match self {
            LogOnly::Role(role) => p.role.as_ref() == Some(role),
            LogOnly::Pod(name) => p.name == *name,
        })
    }
}

impl LogLine {
    /// Parses `2026-12-26T10:00:00.123Z message`; lines without a leading
    /// timestamp are kept whole.
    pub fn parse(raw: &str) -> LogLine {
        let raw = raw.trim_end_matches(['\r', '\n']);
        let (timestamp, text) = match raw.split_once(' ') {
            Some((head, rest)) if is_timestamp(head) => (Some(head.to_string()), rest),
            _ if is_timestamp(raw) => (Some(raw.to_string()), ""),
            _ => (None, raw),
        };
        let text = text.replace('\t', "    ");
        let level = find_level(&text);
        LogLine { timestamp, text, level, note: false, source: None, pod: None }
    }

    /// The same line shown as `text`, its level found again.
    pub fn with_text(&self, text: String) -> LogLine {
        let level = find_level(&text);
        LogLine {
            timestamp: self.timestamp.clone(),
            text,
            level,
            note: self.note,
            source: self.source.clone(),
            pod: self.pod.clone(),
        }
    }
}

fn is_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 20
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[10] == b'T'
        && (s.ends_with('Z') || s[19..].contains(['+', '-']))
}

/// The first level word among the first few words: `ERROR`, `[warn]`,
/// `level=info`, `W1226` is not one.
fn find_level(text: &str) -> Option<(LogLevel, usize, usize)> {
    // A JSON line's `"level"` (or `"lvl"`, `"severity"`) decides.
    if text.trim_start().starts_with('{') {
        for key in ["\"level\":", "\"lvl\":", "\"severity\":"] {
            let Some(at) = text.find(key) else { continue };
            let rest = &text[at + key.len()..];
            let start = at + key.len() + rest.find('"')? + 1;
            let end = start + text[start..].find('"')?;
            return level_of(&text[start..end]).map(|l| (l, start, end));
        }
    }
    let mut words = 0;
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() && words < 6 {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        words += 1;
        let word = &text[start..i];
        if word.eq_ignore_ascii_case("level") && bytes.get(i) == Some(&b'=') {
            continue;
        }
        let Some(level) = level_of(word) else { continue };
        return Some((level, start, i));
    }
    None
}

const LEVEL_KEYS: [&str; 3] = ["level", "lvl", "severity"];
const MESSAGE_KEYS: [&str; 3] = ["msg", "message", "event"];
const TIME_KEYS: [&str; 5] = ["ts", "time", "timestamp", "@timestamp", "t"];

/// A JSON log line as `LEVEL message key=value …`, the time left out (the
/// server's timestamp is shown with `t`); `None` for anything else.
pub fn pretty_json(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let object = value.as_object()?;
    let plain = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let pick = |keys: &[&str]| keys.iter().find_map(|k| object.get(*k)).map(plain);
    let mut parts = Vec::new();
    if let Some(level) = pick(&LEVEL_KEYS) {
        parts.push(level.to_uppercase());
    }
    if let Some(message) = pick(&MESSAGE_KEYS) {
        parts.push(message);
    }
    for (key, value) in object {
        let known = |keys: &[&str]| keys.contains(&key.as_str());
        if known(&LEVEL_KEYS) || known(&MESSAGE_KEYS) || known(&TIME_KEYS) {
            continue;
        }
        let value = plain(value);
        if value.contains(' ') {
            parts.push(format!("{key}={value:?}"));
        } else {
            parts.push(format!("{key}={value}"));
        }
    }
    Some(parts.join(" "))
}

fn level_of(word: &str) -> Option<LogLevel> {
    Some(match word.to_ascii_uppercase().as_str() {
        "ERROR" | "ERR" | "FATAL" | "PANIC" | "CRITICAL" => LogLevel::Error,
        "WARN" | "WARNING" => LogLevel::Warn,
        "INFO" => LogLevel::Info,
        "DEBUG" | "TRACE" => LogLevel::Debug,
        _ => return None,
    })
}

#[derive(Debug, Clone, Default)]
pub struct LogBuffer {
    lines: VecDeque<LogLine>,
    /// Lines dropped from the front so far, so a paused view can stay put.
    dropped: usize,
    /// The `/` filter and its text.
    filter: Option<Regex>,
    filter_text: String,
    /// `!`: warnings and errors only.
    errors_only: bool,
    /// `c` in a workload's logs: one role's or one pod's lines only.
    only: Option<LogOnly>,
    /// With a filter: the absolute numbers (`dropped` + index) of the lines
    /// it keeps, matched once as each line arrives.
    shown: Option<VecDeque<usize>>,
    /// Shown lines dropped from the front so far.
    shown_dropped: usize,
}

impl LogBuffer {
    pub fn push(&mut self, raw: &str) {
        self.push_line(LogLine::parse(raw));
    }

    /// A line from one of several containers.
    pub fn push_from(&mut self, source: Option<&str>, raw: &str) {
        let mut line = LogLine::parse(raw);
        line.source = source.map(String::from);
        self.push_line(line);
    }

    /// A line of one of a workload's pods, marked with `source`.
    pub fn push_pod(&mut self, source: &str, pod: &LogPodRef, raw: &str) {
        let mut line = LogLine::parse(raw);
        (line.source, line.pod) = (Some(source.to_string()), Some(pod.clone()));
        self.push_line(line);
    }

    /// A note of ours between the lines, shown whatever the filters.
    pub fn push_note(&mut self, text: &str) {
        self.push_note_of(None, text);
    }

    /// A note about one of a workload's pods.
    pub fn push_note_of(&mut self, pod: Option<&LogPodRef>, text: &str) {
        let line = LogLine {
            timestamp: None,
            text: format!("— {text} —"),
            level: None,
            note: true,
            source: None,
            pod: pod.cloned(),
        };
        self.push_line(line);
    }

    /// Puts the lines in time order (after several streams sent their
    /// tails); a line without a timestamp stays after the one before it.
    pub fn sort_by_time(&mut self) {
        let mut last = String::new();
        let mut keyed: Vec<(String, usize, LogLine)> = self
            .lines
            .drain(..)
            .enumerate()
            .map(|(i, l)| {
                if let Some(ts) = &l.timestamp {
                    last = ts.clone();
                }
                (last.clone(), i, l)
            })
            .collect();
        keyed.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        self.lines = keyed.into_iter().map(|(_, _, l)| l).collect();
        self.rematch();
    }

    fn push_line(&mut self, line: LogLine) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
            if let Some(shown) = &mut self.shown
                && shown.front() == Some(&self.dropped)
            {
                shown.pop_front();
                self.shown_dropped += 1;
            } else if self.shown.is_none() {
                self.shown_dropped += 1;
            }
            self.dropped += 1;
        }
        let number = self.dropped + self.lines.len();
        let keep = self.keeps(&line);
        if keep && let Some(shown) = &mut self.shown {
            shown.push_back(number);
        }
        self.lines.push_back(line);
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&LogLine> {
        self.lines.get(i)
    }

    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The last timestamp seen, to resume a stream after it.
    pub fn last_timestamp(&self) -> Option<&str> {
        self.lines.iter().rev().find_map(|l| l.timestamp.as_deref())
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        if let Some(shown) = &mut self.shown {
            shown.clear();
        }
    }

    /// `/`: keep the lines the case-insensitive regex (else the plain text)
    /// matches; empty keeps all.
    pub fn set_filter(&mut self, text: &str) {
        self.filter_text = text.to_string();
        self.filter = (!text.is_empty()).then(|| {
            let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).build();
            build(text).or_else(|_| build(&regex::escape(text))).expect("escaped regex")
        });
        self.rematch();
    }

    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }

    /// `!`: warnings and errors only.
    pub fn set_errors_only(&mut self, on: bool) {
        self.errors_only = on;
        self.rematch();
    }

    pub fn errors_only(&self) -> bool {
        self.errors_only
    }

    pub fn set_only(&mut self, only: Option<LogOnly>) {
        self.only = only;
        self.rematch();
    }

    pub fn only(&self) -> Option<&LogOnly> {
        self.only.as_ref()
    }

    /// Lines shown: all, or those the filters keep.
    pub fn visible_len(&self) -> usize {
        self.shown.as_ref().map_or(self.lines.len(), VecDeque::len)
    }

    /// The `i`th shown line.
    pub fn visible(&self, i: usize) -> Option<&LogLine> {
        match &self.shown {
            Some(shown) => self.lines.get(shown.get(i)? - self.dropped),
            None => self.lines.get(i),
        }
    }

    /// Shown lines dropped from the front so far, so a paused view can stay
    /// on the same lines.
    pub fn shown_dropped(&self) -> usize {
        self.shown_dropped
    }

    fn keeps(&self, line: &LogLine) -> bool {
        if self.only.as_ref().is_some_and(|o| !o.keeps(line)) {
            return false;
        }
        if line.note {
            return true;
        }
        let level_ok = !self.errors_only
            || matches!(line.level, Some((LogLevel::Error | LogLevel::Warn, _, _)));
        level_ok
            && self.filter.as_ref().is_none_or(|f| {
                f.is_match(&line.text)
                    || line.source.as_ref().is_some_and(|s| f.is_match(s))
                    || line.pod.as_ref().is_some_and(|p| f.is_match(&p.name))
            })
    }

    /// Matches every line again after the filters changed.
    fn rematch(&mut self) {
        self.shown_dropped = 0;
        self.shown =
            (self.filter.is_some() || self.errors_only || self.only.is_some()).then(|| {
                let dropped = self.dropped;
                self.lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| self.keeps(l))
                    .map(|(i, _)| dropped + i)
                    .collect()
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_and_levels_parse() {
        let l = LogLine::parse("2026-12-26T10:05:12.000000000Z WARN slow upstream: 1200ms");
        assert_eq!(l.timestamp.as_deref(), Some("2026-12-26T10:05:12.000000000Z"));
        assert_eq!(l.text, "WARN slow upstream: 1200ms");
        assert_eq!(l.level, Some((LogLevel::Warn, 0, 4)));
    }

    #[test]
    fn level_forms() {
        let level = |s: &str| LogLine::parse(s).level.map(|(l, _, _)| l);
        assert_eq!(level("[error] boom"), Some(LogLevel::Error));
        assert_eq!(level("ts=1 level=info msg=hi"), Some(LogLevel::Info));
        assert_eq!(level("10:00 Warning: disk"), Some(LogLevel::Warn));
        assert_eq!(level("GET /healthz 200"), None);
        assert_eq!(level("a b c d e f ERROR too far"), None);
    }

    #[test]
    fn lines_without_timestamps_stay_whole() {
        let l = LogLine::parse("plain line\r\n");
        assert_eq!((l.timestamp, l.text.as_str()), (None, "plain line"));
        assert_eq!(
            LogLine::parse("2026-12-26T10:00:00+02:00 x").timestamp.as_deref(),
            Some("2026-12-26T10:00:00+02:00")
        );
    }

    #[test]
    fn tabs_become_spaces() {
        assert_eq!(LogLine::parse("a\tb").text, "a    b");
    }

    #[test]
    fn json_lines_take_their_level_field() {
        let l = LogLine::parse(r#"{"ts":1,"level":"warn","msg":"slow"}"#);
        let (level, a, b) = l.level.unwrap();
        assert_eq!((level, &l.text[a..b]), (LogLevel::Warn, "warn"));
    }

    #[test]
    fn filters_keep_matching_lines_and_follow_new_ones() {
        let mut b = LogBuffer::default();
        for l in ["INFO start", "WARN slow", "ERROR boom", "INFO done"] {
            b.push(l);
        }
        b.set_errors_only(true);
        assert_eq!(b.visible_len(), 2);
        b.set_filter("boom");
        assert_eq!((b.visible_len(), b.visible(0).unwrap().text.as_str()), (1, "ERROR boom"));
        b.push("ERROR boom again");
        assert_eq!(b.visible_len(), 2, "new lines are matched as they come");
        b.set_filter("");
        b.set_errors_only(false);
        assert_eq!(b.visible_len(), 5);
    }

    #[test]
    fn filtered_lines_drop_with_the_buffer() {
        let mut b = LogBuffer::default();
        b.set_filter("keep");
        for i in 0..MAX_LINES + 2 {
            b.push(if i < 2 { "keep early" } else { "other" });
        }
        assert_eq!(b.visible_len(), 0, "both kept lines were the first dropped");
        assert_eq!(b.shown_dropped(), 2);
    }

    #[test]
    fn json_lines_pretty_print() {
        let line = r#"{"ts":"2026-12-26T10:00:00Z","level":"error","msg":"upstream timed out","after_ms":1200,"route":"/cart checkout"}"#;
        assert_eq!(
            pretty_json(line).as_deref(),
            Some(r#"ERROR upstream timed out after_ms=1200 route="/cart checkout""#)
        );
        assert_eq!(pretty_json("INFO plain"), None);
        assert_eq!(pretty_json("{not json"), None);
    }

    #[test]
    fn notes_show_whatever_the_filters() {
        let mut b = LogBuffer::default();
        b.set_errors_only(true);
        b.push("INFO a");
        b.push_note("reconnected");
        assert_eq!(b.visible_len(), 1);
        let note = b.visible(0).unwrap();
        assert!(note.note && note.text == "— reconnected —");
    }

    #[test]
    fn several_containers_merge_in_time_order_and_filter_by_name() {
        let mut b = LogBuffer::default();
        b.push_from(Some("app"), "2026-12-26T10:00:02Z INFO app two");
        b.push_from(Some("app"), "2026-12-26T10:00:04Z INFO app four");
        b.push_from(Some("init"), "2026-12-26T10:00:01Z INFO init one");
        b.push_from(Some("init"), "2026-12-26T10:00:03Z INFO init three");
        b.sort_by_time();
        let texts: Vec<_> =
            (0..b.visible_len()).map(|i| b.visible(i).unwrap().text.clone()).collect();
        assert_eq!(texts, ["INFO init one", "INFO app two", "INFO init three", "INFO app four"]);
        b.set_filter("init");
        assert_eq!(b.visible_len(), 2, "the container name matches too");
    }

    #[test]
    fn the_buffer_is_bounded() {
        let mut b = LogBuffer::default();
        for i in 0..MAX_LINES + 5 {
            b.push(&format!("2026-12-26T10:00:00.{i:09}Z line {i}"));
        }
        assert_eq!(b.len(), MAX_LINES);
        assert_eq!(b.dropped(), 5);
        assert_eq!(b.get(0).unwrap().text, "line 5");
        assert_eq!(
            b.last_timestamp(),
            Some(format!("2026-12-26T10:00:00.{:09}Z", MAX_LINES + 4).as_str())
        );
    }
}
