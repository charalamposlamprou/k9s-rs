//! A bounded log buffer. Each line is parsed once, as it arrives, into its
//! timestamp, its level word and its text.

use std::collections::VecDeque;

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
        LogLine { timestamp, text, level }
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
        let level = match word.to_ascii_uppercase().as_str() {
            "ERROR" | "ERR" | "FATAL" | "PANIC" | "CRITICAL" => LogLevel::Error,
            "WARN" | "WARNING" => LogLevel::Warn,
            "INFO" => LogLevel::Info,
            "DEBUG" | "TRACE" => LogLevel::Debug,
            _ => continue,
        };
        return Some((level, start, i));
    }
    None
}

#[derive(Debug, Clone, Default)]
pub struct LogBuffer {
    lines: VecDeque<LogLine>,
    /// Lines dropped from the front so far, so a paused view can stay put.
    dropped: usize,
}

impl LogBuffer {
    pub fn push(&mut self, raw: &str) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back(LogLine::parse(raw));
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
