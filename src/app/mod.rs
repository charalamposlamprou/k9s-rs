//! Application state. [`App::update`] is synchronous and does no I/O: it
//! changes state and returns [`Effect`]s for the runtime to carry out, whose
//! results come back as further [`AppEvent`]s.

pub mod keymap;

use crossterm::event::{Event, KeyEventKind};

use crate::cluster::ClusterInfo;
use keymap::Action;

/// Everything the UI loop reacts to.
#[derive(Debug)]
pub enum AppEvent {
    Input(Event),
    /// Once a second: ages and clocks move on.
    Tick,
    ServerVersion(Result<String, String>),
}

/// Work the app asks the runtime to do off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    FetchServerVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerVersion {
    Loading,
    Known(String),
    Failed(String),
}

pub struct App {
    pub info: ClusterInfo,
    pub namespace: String,
    pub readonly: bool,
    pub server_version: ServerVersion,
    quit: bool,
    dirty: bool,
}

impl App {
    pub fn new(info: ClusterInfo, namespace: String, readonly: bool) -> Self {
        Self { info, namespace, readonly, server_version: ServerVersion::Loading, quit: false, dirty: true }
    }

    /// The effects to run once, before the first event.
    pub fn start(&mut self) -> Vec<Effect> {
        vec![Effect::FetchServerVersion]
    }

    pub fn update(&mut self, event: AppEvent) -> Vec<Effect> {
        match event {
            AppEvent::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => match keymap::global(key) {
                Some(Action::Quit) => self.quit = true,
                None => {}
            },
            AppEvent::Input(Event::Resize(..)) => self.dirty = true,
            AppEvent::Input(_) => {}
            AppEvent::Tick => {}
            AppEvent::ServerVersion(res) => {
                self.server_version = match res {
                    Ok(v) => ServerVersion::Known(v),
                    Err(e) => ServerVersion::Failed(e),
                };
                self.dirty = true;
            }
        }
        Vec::new()
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Whether a redraw is needed; clears the flag.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn app() -> App {
        App::new(FakeCluster::info(), "default".into(), false)
    }

    fn key(code: KeyCode, mods: KeyModifiers) -> AppEvent {
        AppEvent::Input(Event::Key(KeyEvent::new(code, mods)))
    }

    #[test]
    fn starts_by_fetching_the_server_version() {
        let mut app = app();
        assert_eq!(app.start(), vec![Effect::FetchServerVersion]);
        assert_eq!(app.server_version, ServerVersion::Loading);
    }

    #[test]
    fn version_result_is_shown() {
        let mut app = app();
        app.take_dirty();
        app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
        assert_eq!(app.server_version, ServerVersion::Known("v1.35.0".into()));
        assert!(app.take_dirty());
        app.update(AppEvent::ServerVersion(Err("connection refused".into())));
        assert_eq!(app.server_version, ServerVersion::Failed("connection refused".into()));
    }

    #[test]
    fn q_and_ctrl_c_quit() {
        for ev in [key(KeyCode::Char('q'), KeyModifiers::NONE), key(KeyCode::Char('c'), KeyModifiers::CONTROL)] {
            let mut app = app();
            app.update(ev);
            assert!(app.should_quit());
        }
    }

    #[test]
    fn key_release_is_ignored() {
        let mut app = app();
        let mut ev = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
        ev.kind = KeyEventKind::Release;
        app.update(AppEvent::Input(Event::Key(ev)));
        assert!(!app.should_quit());
    }
}
