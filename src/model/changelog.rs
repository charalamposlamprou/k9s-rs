//! What's new: the notes of each release, from `CHANGELOG.md` (compiled in),
//! and the notice after an upgrade.

use std::path::Path;

use crate::state::State;
use crate::update::Version;

/// The changelog this binary was built with.
pub const CHANGELOG: &str = include_str!("../../CHANGELOG.md");

/// A fixed changelog for tests of the views, which must not change when a
/// release adds an entry to the real one.
#[cfg(test)]
pub const TEST_CHANGELOG: &str = "# Changelog

## v0.38.0 — See what changed outside git
- `:whatsnew` shows the notes of each release
- After an upgrade, a notice says so once

## v0.37.0 — Faster lists
- Big lists scroll without a stall
- **Sorting** keeps the selection

## v0.36.0 — Port-forwards
- `shift-f` forwards a port

Earlier versions: https://github.com/charalamposlamprou/k9s-rs/releases
";

/// Where older notes are.
pub const EARLIER: &str = "Earlier versions: https://github.com/charalamposlamprou/k9s-rs/releases";

/// One release's notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Such as `v0.38.0`.
    pub version: String,
    pub title: String,
    pub notes: Vec<String>,
}

/// The releases in `text`, in file order (newest first): `## vX.Y.Z — title`
/// headings, each followed by `- ` or `* ` bullets. A bullet's indented
/// continuation lines and nested bullets are part of it (joined by a
/// space). Fenced code, other `## ` headings and anything else are skipped.
pub fn parse(text: &str) -> Vec<Release> {
    let mut out: Vec<Release> = Vec::new();
    let mut fenced = false;
    // Whether the last line was a bullet or its continuation.
    let mut open = false;
    for line in text.lines().map(str::trim_end) {
        let body = line.trim_start();
        if body.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let indented = line.len() != body.len();
        if let Some(head) = line.strip_prefix("## ") {
            open = false;
            let (version, title) = head.split_once(" — ").unwrap_or((head, ""));
            if let Some(v) = Version::parse(version) {
                out.push(Release { version: v.to_string(), title: title.trim().to_owned(), notes: Vec::new() });
            }
            continue;
        }
        let Some(last) = out.last_mut() else { continue };
        let bullet = body.strip_prefix("- ").or_else(|| body.strip_prefix("* "));
        match bullet {
            Some(note) if !indented || !open => {
                last.notes.push(note.trim().to_owned());
                open = true;
            }
            _ if open && indented && !body.is_empty() => {
                let more = bullet.unwrap_or(body).trim();
                if let Some(n) = last.notes.last_mut() {
                    n.push(' ');
                    n.push_str(more);
                }
            }
            _ => open = false,
        }
    }
    out
}

/// `text` without `**` bold markers (backticks stay).
fn plain(text: &str) -> String {
    text.replace("**", "")
}

/// The `:whatsnew` document: a heading line and the bullets per release,
/// `(current)` after the running version's, and a pointer to older notes.
pub fn lines(releases: &[Release], current: &str) -> Vec<String> {
    let current = Version::parse(current).map(|v| v.to_string());
    let mut out = Vec::new();
    for r in releases {
        let mark = if current.as_deref() == Some(r.version.as_str()) { " (current)" } else { "" };
        out.push(format!("{} — {}{mark}", r.version, plain(&r.title)));
        out.extend(r.notes.iter().map(|n| format!("  - {}", plain(n))));
        out.push(String::new());
    }
    out.push(EARLIER.to_owned());
    out
}

/// The notice after an upgrade, given the version seen last and this one.
/// None on a first start, with no change, on a downgrade, or when either
/// isn't a release version.
pub fn notice(last: Option<&str>, current: &str) -> Option<String> {
    let (last, current) = (Version::parse(last?)?, Version::parse(current)?);
    (current > last).then(|| format!("updated to {current} — :whatsnew shows what changed"))
}

/// What startup decides about the version: the notice to show, and the
/// version to record in `state.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Start {
    /// The upgrade notice, if any.
    pub notice: Option<String>,
    /// `current`, when the state file doesn't have it yet. The write is
    /// left to the caller, so it can run off the startup path (in the
    /// background, after the first requests are out).
    pub record: Option<String>,
}

/// At startup: the upgrade notice, if any; and whether `current` must be
/// recorded as the version seen. Nothing is written here; at most the
/// state file at `path` is read. A missing or broken state file is a first
/// start: no notice, and the version is to be recorded. A good state file
/// without a version was written by a release from before the notice: that
/// is an upgrade too.
pub fn on_start(path: Option<&Path>, state: &State, current: &str) -> Start {
    let notice = match state.last_version.as_deref() {
        Some(last) => notice(Some(last), current),
        None if path.is_some_and(state_file_is_good) => {
            Version::parse(current).map(|v| format!("updated to {v} — :whatsnew shows what changed"))
        }
        None => None,
    };
    let record = (state.last_version.as_deref() != Some(current)).then(|| current.to_owned());
    Start { notice, record }
}

/// Whether `path` holds a state file that parses.
fn state_file_is_good(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|t| toml::from_str::<State>(&t).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str =
        "# Changelog\n\n## v0.2.0 — Second\n- one\n- two\n\n## v0.1.0 — First\n- only\n\nEarlier versions: x\n";

    #[test]
    fn parse_reads_versions_titles_and_bullets_in_order() {
        let r = parse(SAMPLE);
        assert_eq!(
            r,
            vec![
                Release { version: "v0.2.0".into(), title: "Second".into(), notes: vec!["one".into(), "two".into()] },
                Release { version: "v0.1.0".into(), title: "First".into(), notes: vec!["only".into()] },
            ]
        );
    }

    #[test]
    fn parse_survives_windows_line_endings_and_trailing_spaces() {
        let r = parse("# Changelog\r\n\r\n## v0.2.0 — Second  \r\n- one  \r\n");
        assert_eq!(r, vec![Release { version: "v0.2.0".into(), title: "Second".into(), notes: vec!["one".into()] }]);
    }

    fn notes(text: &str) -> Vec<String> {
        parse(&format!("## v0.1.0 — T\n{text}")).remove(0).notes
    }

    #[test]
    fn parse_skips_fenced_code() {
        assert_eq!(notes("- a\n```\n- not\n## v9.9.9 — no\n```\n- b\n"), vec!["a", "b"]);
    }

    #[test]
    fn parse_joins_continuation_lines_and_nested_bullets_to_their_bullet() {
        assert_eq!(notes("- a\n  more of a\n  - nested\n- b\n"), vec!["a more of a nested", "b"]);
        assert_eq!(notes("- a\n\n  not part\n- b"), vec!["a", "b"]);
    }

    #[test]
    fn parse_accepts_star_bullets() {
        assert_eq!(notes("* a\n- b\n"), vec!["a", "b"]);
    }

    #[test]
    fn parse_ignores_headings_that_are_not_releases() {
        let r = parse("## v0.2.0 — Two\n- a\n## Notes\n- b\n## v0.1.0 — One\n- c\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].notes, vec!["a", "b"]);
        assert_eq!(r[1].notes, vec!["c"]);
    }

    #[test]
    fn lines_strip_bold_but_keep_backticks() {
        let r = parse("## v0.1.0 — **T**\n- **bold** and `code`\n");
        let l = lines(&r, "0.1.0");
        assert_eq!(l[0], "v0.1.0 — T (current)");
        assert_eq!(l[1], "  - bold and `code`");
    }

    #[test]
    fn the_embedded_changelog_has_every_backfilled_version_newest_first() {
        let r = parse(CHANGELOG);
        let versions: Vec<&str> = r.iter().map(|r| r.version.as_str()).collect();
        let parsed: Vec<Version> = versions.iter().map(|v| Version::parse(v).unwrap()).collect();
        assert!(parsed.windows(2).all(|w| w[0] > w[1]), "{versions:?}");
        assert_eq!(versions.last(), Some(&"v0.30.0"));
        assert!(versions.contains(&"v0.38.0"));
        assert!(r.iter().all(|r| !r.title.is_empty() && !r.notes.is_empty()), "{r:?}");
        assert!(CHANGELOG.trim_end().ends_with(EARLIER));
    }

    #[test]
    fn the_test_changelog_parses() {
        let r = parse(TEST_CHANGELOG);
        assert_eq!(r.len(), 3);
        assert!(TEST_CHANGELOG.trim_end().ends_with(EARLIER));
    }

    #[test]
    fn lines_mark_the_running_version_only() {
        let l = lines(&parse(SAMPLE), "0.1.0");
        assert_eq!(l[0], "v0.2.0 — Second");
        assert!(l.contains(&"v0.1.0 — First (current)".to_string()), "{l:?}");
        assert_eq!(l.iter().filter(|l| l.contains("(current)")).count(), 1);
        assert!(l.contains(&"  - one".to_string()));
        assert_eq!(l.last().map(String::as_str), Some(EARLIER));
    }

    #[test]
    fn a_running_version_not_in_the_changelog_is_not_marked() {
        let l = lines(&parse(SAMPLE), "9.9.9");
        assert!(!l.iter().any(|l| l.contains("(current)")), "{l:?}");
        assert!(!l.is_empty());
        assert!(lines(&[], "garbage").len() <= 2);
    }

    #[test]
    fn notice_after_an_upgrade_only() {
        assert_eq!(
            notice(Some("0.37.0"), "0.38.0").as_deref(),
            Some("updated to v0.38.0 — :whatsnew shows what changed")
        );
        assert_eq!(notice(None, "0.38.0"), None);
        assert_eq!(notice(Some("0.38.0"), "0.38.0"), None);
        assert_eq!(notice(Some("0.39.0"), "0.38.0"), None);
        assert_eq!(notice(Some("garbage"), "0.38.0"), None);
        assert_eq!(notice(Some("0.37.0"), "dev"), None);
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("k9s-rs-whatsnew-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// `on_start`, then the write the caller makes in the background.
    fn start_and_record(path: Option<&Path>, state: &State, current: &str) -> Option<String> {
        let start = on_start(path, state, current);
        if let (Some(path), Some(version)) = (path, &start.record) {
            crate::state::save_version(path, version).unwrap();
        }
        start.notice
    }

    #[test]
    fn on_start_decides_without_writing_the_state_file() {
        let path = dir("nowrite").join("state.toml");
        let state = crate::state::load_state(&path);
        let start = on_start(Some(&path), &state, "0.38.0");
        assert!(!path.exists(), "the version write belongs off the startup path");
        assert_eq!(start, Start { notice: None, record: Some("0.38.0".into()) });
        let seen = State { last_version: Some("0.38.0".into()), ..State::default() };
        assert_eq!(on_start(Some(&path), &seen, "0.38.0"), Start::default());
    }

    #[test]
    fn on_start_shows_an_upgrade_once() {
        let path = dir("once").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "last_version = \"0.37.0\"\n").unwrap();
        let state = crate::state::load_state(&path);
        assert!(start_and_record(Some(&path), &state, "0.38.0").is_some());
        let state = crate::state::load_state(&path);
        assert_eq!(state.last_version.as_deref(), Some("0.38.0"));
        assert_eq!(start_and_record(Some(&path), &state, "0.38.0"), None);
    }

    #[test]
    fn on_start_is_quiet_on_a_first_start_and_records_the_version() {
        let path = dir("first").join("state.toml");
        let state = crate::state::load_state(&path);
        assert_eq!(start_and_record(Some(&path), &state, "0.38.0"), None);
        assert_eq!(crate::state::load_state(&path).last_version.as_deref(), Some("0.38.0"));
    }

    #[test]
    fn on_start_records_a_downgrade_without_a_notice() {
        let path = dir("down").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "last_version = \"0.39.0\"\n").unwrap();
        let state = crate::state::load_state(&path);
        assert_eq!(start_and_record(Some(&path), &state, "0.38.0"), None);
        assert_eq!(crate::state::load_state(&path).last_version.as_deref(), Some("0.38.0"));
    }

    #[test]
    fn on_start_with_a_corrupt_state_is_quiet_and_rewrites_it() {
        let path = dir("corrupt").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "this is [not toml").unwrap();
        let state = crate::state::load_state(&path);
        assert_eq!(start_and_record(Some(&path), &state, "0.38.0"), None);
        assert_eq!(crate::state::load_state(&path).last_version.as_deref(), Some("0.38.0"));
    }

    #[test]
    fn on_start_keeps_the_remembered_namespaces() {
        let path = dir("keep").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "last_version = \"0.37.0\"\n[contexts.prod]\nfavorites = [\"a\"]\n").unwrap();
        let state = crate::state::load_state(&path);
        start_and_record(Some(&path), &state, "0.38.0");
        assert_eq!(crate::state::load_state(&path).contexts["prod"].favorites, vec!["a".to_string()]);
    }

    #[test]
    fn on_start_with_a_state_from_before_the_notice_is_an_upgrade() {
        let path = dir("older").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[contexts.prod]\nfavorites = [\"a\"]\n").unwrap();
        let state = crate::state::load_state(&path);
        assert_eq!(
            start_and_record(Some(&path), &state, "0.38.0").as_deref(),
            Some("updated to v0.38.0 — :whatsnew shows what changed")
        );
        let state = crate::state::load_state(&path);
        assert_eq!(state.last_version.as_deref(), Some("0.38.0"));
        assert_eq!(state.contexts["prod"].favorites, vec!["a".to_string()]);
        assert_eq!(start_and_record(Some(&path), &state, "0.38.0"), None);
    }

    #[test]
    fn on_start_with_an_empty_state_file_is_an_upgrade() {
        let path = dir("empty").join("state.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        let state = crate::state::load_state(&path);
        assert!(start_and_record(Some(&path), &state, "0.38.0").is_some());
        assert_eq!(start_and_record(None, &State::default(), "0.38.0"), None);
        assert_eq!(start_and_record(Some(&path), &State::default(), "dev"), None);
    }

    #[test]
    fn on_start_without_a_state_directory_still_gives_the_notice() {
        let state = State { last_version: Some("0.37.0".into()), ..State::default() };
        assert!(start_and_record(None, &state, "0.38.0").is_some());
    }
}
