//! Reads the config file again while k9s-rs runs. The file is small, so it
//! is read twice a second rather than watched: that also sees editors that
//! replace it, symlinks and network homes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use app::Settings;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use crate::config::{self, FileText};

const POLL: Duration = Duration::from_millis(500);

/// The config file's changes, and what is needed to apply them.
pub struct Reload {
    pub path: PathBuf,
    /// `--readonly`: holds whatever the file says.
    pub cli_readonly: bool,
    pub contexts: Vec<String>,
    /// The last text that could be used.
    good: Option<String>,
    pub changes: UnboundedReceiver<FileText>,
}

/// What a changed file means for the app and for drawing.
pub type Reloaded = (Settings, HashMap<String, ui::Theme>);

impl Reload {
    /// Watches `path`, last read as `text`.
    pub fn new(path: &Path, text: FileText, cli_readonly: bool, contexts: Vec<String>) -> Reload {
        let good = text.clone().ok().flatten().filter(|t| config::check(t).is_ok());
        let changes = watch(path.to_path_buf(), text);
        Reload { path: path.to_path_buf(), cli_readonly, contexts, good, changes }
    }

    /// The settings in a changed file, or why it can't be used: nothing of a
    /// broken file is applied, and a missing one takes no guardrail away.
    pub fn settings(&mut self, text: FileText) -> Result<Reloaded, String> {
        let text = text?.ok_or("the file is gone")?;
        let (config, unknown) = config::check(&text)?;
        self.good = Some(text);
        let mut settings = config.settings(Some(&self.path), self.cli_readonly, &self.contexts);
        if !unknown.is_empty() {
            settings.warning = Some(format!("ignoring unknown keys {}", unknown.join(", ")));
        }
        Ok((settings, config.themes()))
    }

    /// What the file says of the contexts there are now, if they are others
    /// than before: a new one may be read-only.
    pub fn with_contexts(&mut self, names: Vec<String>) -> Option<Settings> {
        if names == self.contexts {
            return None;
        }
        self.contexts = names;
        let (config, _) = config::check(self.good.as_ref()?).ok()?;
        Some(config.settings(Some(&self.path), self.cli_readonly, &self.contexts))
    }
}

/// Sends the file's text each time it changes.
fn watch(path: PathBuf, text: FileText) -> UnboundedReceiver<FileText> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let mut watched = Watched { sent: text, seen: None };
        while !tx.is_closed() {
            std::thread::sleep(POLL);
            if let Some(text) = watched.next(config::read(&path))
                && tx.send(text).is_err()
            {
                return;
            }
        }
    });
    rx
}

struct Watched {
    sent: FileText,
    /// Read last time, not sent yet.
    seen: Option<FileText>,
}

impl Watched {
    /// What to send now that `read` was read: a change read the same twice,
    /// so that a file half written, or missing while it is replaced, isn't
    /// taken as one.
    fn next(&mut self, read: FileText) -> Option<FileText> {
        if read == self.sent {
            self.seen = None;
            return None;
        }
        if self.seen.as_ref() != Some(&read) {
            self.seen = Some(read);
            return None;
        }
        self.seen = None;
        self.sent = read.clone();
        Some(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reload(cli_readonly: bool) -> Reload {
        let (_, changes) = mpsc::unbounded_channel();
        let contexts = vec!["prod".into(), "dev".into()];
        Reload { path: "/x/config.toml".into(), cli_readonly, contexts, good: None, changes }
    }

    fn text(s: &str) -> FileText {
        Ok(Some(s.into()))
    }

    #[test]
    fn a_change_is_sent_once_it_is_read_the_same_twice() {
        let mut w = Watched { sent: text("a"), seen: None };
        assert_eq!(w.next(text("a")), None);
        assert_eq!(w.next(text("b")), None);
        assert_eq!(w.next(text("bc")), None, "still being written");
        assert_eq!(w.next(text("bc")), Some(text("bc")));
        assert_eq!(w.next(text("bc")), None, "once");
        assert_eq!(w.next(Ok(None)), None);
        assert_eq!(w.next(text("bc")), None, "replaced by the same");
        assert_eq!(w.next(Ok(None)), None);
        assert_eq!(w.next(Ok(None)), Some(Ok(None)), "gone");
    }

    #[test]
    fn a_broken_or_missing_file_gives_no_settings() {
        let mut r = reload(false);
        let e = r.settings(text("view = 'svc'\nreadonly = [")).unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        let e = r.settings(text("skin = 'neon'")).unwrap_err();
        assert!(e.contains("no skin named \"neon\""), "{e}");
        assert_eq!(r.settings(Ok(None)).unwrap_err(), "the file is gone");
    }

    #[test]
    fn readonly_on_the_command_line_holds() {
        let file = "readonly = false\n[[context]]\nmatch = 'dev'\nreadonly = false";
        assert!(reload(true).settings(text(file)).unwrap().0.readonly);
        assert!(!reload(false).settings(text(file)).unwrap().0.readonly);
    }

    #[test]
    fn unknown_keys_are_a_warning() {
        let (settings, _) = reload(false).settings(text("vew = 'svc'")).unwrap();
        assert_eq!(settings.warning.as_deref(), Some("ignoring unknown keys vew"));
    }

    #[test]
    fn a_context_that_comes_later_is_read_only_too() {
        let mut r = reload(false);
        let all = |more: &str| vec!["dev".to_string(), more.to_string()];
        assert!(r.with_contexts(all("prod-eu")).is_none(), "no config, no rules");
        let config = "[[context]]\nmatch = '*prod*'\nreadonly = true";
        r.settings(text(config)).unwrap();
        assert!(r.with_contexts(all("prod-eu")).is_none(), "nothing new");
        // A broken file since doesn't take the rules away.
        r.settings(text("skin = 'neon'")).unwrap_err();
        let rules = r.with_contexts(all("prod-us")).unwrap();
        assert_eq!(rules.readonly_contexts, ["prod-us"]);
    }
}
