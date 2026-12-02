//! Application state. [`App::update`] is synchronous and does no I/O: it
//! changes state and returns [`Effect`]s for the runtime to carry out, whose
//! results come back as further [`AppEvent`]s.

pub mod command;
pub mod keymap;
pub mod prompt;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::cluster::{ClusterInfo, WatchParams};
use crate::model::age;
use crate::model::columns::ColumnSet;
use crate::model::registry::{Registry, ResourceKind};
use crate::model::row::RowRef;
use crate::model::table::TableModel;
use command::{Command, NsArg};
use keymap::Action;
use prompt::Prompt;

pub type ViewId = u64;

const FLASH_FOR: Duration = Duration::from_secs(5);

/// Everything the UI loop reacts to.
#[derive(Debug)]
pub enum AppEvent {
    Input(Event),
    /// Once a second: ages and clocks move on.
    Tick,
    ServerVersion(Result<String, String>),
    /// Discovery results: `fresh` is false for the on-disk cache.
    Discovered {
        kinds: Vec<ResourceKind>,
        fresh: bool,
    },
    DiscoveryFailed(String),
    Rows {
        view: ViewId,
        rows: Vec<RowRef>,
    },
    WatchError {
        view: ViewId,
        error: String,
    },
}

/// Work the app asks the runtime to do off the UI thread.
#[derive(Debug, Clone)]
pub enum Effect {
    FetchServerVersion,
    Discover,
    Watch { view: ViewId, kind: Box<ResourceKind>, params: WatchParams, columns: Arc<ColumnSet> },
    Unwatch(ViewId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerVersion {
    Loading,
    Known(String),
    Failed(String),
}

pub struct TableView {
    pub id: ViewId,
    pub kind: ResourceKind,
    /// `None` is all namespaces; always `None` for cluster-scoped kinds.
    pub namespace: Option<String>,
    pub model: TableModel,
    /// The watch's last error, cleared by the next snapshot.
    pub error: Option<String>,
}

impl TableView {
    /// "pods(shop)", "pods(all)", "nodes".
    pub fn title(&self) -> String {
        match (&self.namespace, self.kind.namespaced) {
            (_, false) => self.kind.plural.clone(),
            (Some(ns), true) => format!("{}({ns})", self.kind.plural),
            (None, true) => format!("{}(all)", self.kind.plural),
        }
    }

    pub fn shows_namespace(&self) -> bool {
        self.kind.namespaced && self.namespace.is_none()
    }
}

pub enum View {
    Table(TableView),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub text: String,
    pub error: bool,
    until: Instant,
}

pub struct App {
    pub info: ClusterInfo,
    /// The namespace new views open in; `None` is all namespaces.
    pub namespace: Option<String>,
    pub readonly: bool,
    pub server_version: ServerVersion,
    pub registry: Registry,
    pub views: Vec<View>,
    pub prompt: Option<Prompt>,
    pub flash: Option<Flash>,
    /// Unix seconds, refreshed every tick; ages are drawn against it.
    pub now: i64,
    /// Rows the table showed in the last frame, for page up/down.
    pub page: usize,
    next_view: ViewId,
    quit: bool,
    dirty: bool,
}

impl App {
    pub fn new(info: ClusterInfo, namespace: String, readonly: bool) -> Self {
        Self {
            info,
            namespace: Some(namespace),
            readonly,
            server_version: ServerVersion::Loading,
            registry: Registry::builtin(),
            views: Vec::new(),
            prompt: None,
            flash: None,
            now: age::now(),
            page: 20,
            next_view: 1,
            quit: false,
            dirty: true,
        }
    }

    /// The effects to run once, before the first event: pods in the start
    /// namespace, as k9s users expect.
    pub fn start(&mut self) -> Vec<Effect> {
        let mut effects = vec![Effect::FetchServerVersion, Effect::Discover];
        effects.extend(self.open("pods", None).unwrap_or_default());
        effects
    }

    pub fn top(&self) -> Option<&View> {
        self.views.last()
    }

    pub fn top_mut(&mut self) -> Option<&mut View> {
        self.views.last_mut()
    }

    pub fn update(&mut self, event: AppEvent) -> Vec<Effect> {
        match event {
            AppEvent::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                self.dirty = true;
                if self.prompt.is_some() {
                    return self.prompt_key(key);
                }
                return self.table_key(key);
            }
            AppEvent::Input(Event::Resize(..)) => self.dirty = true,
            AppEvent::Input(_) => {}
            AppEvent::Tick => {
                self.now = age::now();
                if self.flash.as_ref().is_some_and(|f| f.until <= Instant::now()) {
                    self.flash = None;
                }
                // Ages moved on.
                self.dirty = true;
            }
            AppEvent::ServerVersion(res) => {
                self.server_version = match res {
                    Ok(v) => ServerVersion::Known(v),
                    Err(e) => ServerVersion::Failed(e),
                };
                self.dirty = true;
            }
            AppEvent::Discovered { kinds, .. } => {
                self.registry = Registry::new(kinds);
                if let Some(p) = &mut self.prompt {
                    let input = std::mem::take(&mut p.input);
                    *p = Prompt::new(&self.registry);
                    input.chars().for_each(|c| p.push(c, &self.registry));
                }
                self.dirty = true;
            }
            AppEvent::DiscoveryFailed(e) => self.flash_error(format!("discovery failed: {e}")),
            AppEvent::Rows { view, rows } => {
                if let Some(t) = self.table_by_id(view) {
                    t.model.set_rows(rows);
                    t.error = None;
                    self.dirty = true;
                }
            }
            AppEvent::WatchError { view, error } => {
                if let Some(t) = self.table_by_id(view) {
                    t.error = Some(error);
                    self.dirty = true;
                }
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

    pub fn flash_info(&mut self, text: impl Into<String>) {
        self.flash = Some(Flash { text: text.into(), error: false, until: Instant::now() + FLASH_FOR });
        self.dirty = true;
    }

    pub fn flash_error(&mut self, text: impl Into<String>) {
        self.flash = Some(Flash { text: text.into(), error: true, until: Instant::now() + FLASH_FOR });
        self.dirty = true;
    }

    fn table_by_id(&mut self, id: ViewId) -> Option<&mut TableView> {
        self.views.iter_mut().find_map(|v| match v {
            View::Table(t) if t.id == id => Some(t),
            _ => None,
        })
    }

    fn top_table(&mut self) -> Option<&mut TableView> {
        match self.views.last_mut() {
            Some(View::Table(t)) => Some(t),
            None => None,
        }
    }

    fn table_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(action) = keymap::table(key) else { return Vec::new() };
        let page = self.page.max(1) as isize;
        let model = self.top_table().map(|t| &mut t.model);
        match action {
            Action::Quit => self.quit = true,
            Action::Command => self.prompt = Some(Prompt::new(&self.registry)),
            Action::Back => return self.back(),
            Action::Up => model.into_iter().for_each(|m| m.move_by(-1)),
            Action::Down => model.into_iter().for_each(|m| m.move_by(1)),
            Action::PageUp => model.into_iter().for_each(|m| m.move_by(-page)),
            Action::PageDown => model.into_iter().for_each(|m| m.move_by(page)),
            Action::Top => model.into_iter().for_each(|m| m.move_to(0)),
            Action::Bottom => model.into_iter().for_each(TableModel::move_to_end),
        }
        Vec::new()
    }

    fn prompt_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if keymap::global(key) == Some(Action::Quit) {
            self.quit = true;
            return Vec::new();
        }
        let Some(p) = self.prompt.as_mut() else { return Vec::new() };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let reg = &self.registry;
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Enter => {
                let input = p.resolved(reg);
                self.prompt = None;
                return self.run(&input);
            }
            KeyCode::Tab | KeyCode::Right => p.complete(),
            KeyCode::Down => p.cycle(true),
            KeyCode::Up | KeyCode::BackTab => p.cycle(false),
            KeyCode::Backspace if p.input.is_empty() => self.prompt = None,
            KeyCode::Backspace => p.backspace(reg),
            KeyCode::Char('u') if ctrl => p.clear(reg),
            KeyCode::Char('w') if ctrl => p.delete_word(reg),
            KeyCode::Char(c) if !ctrl => p.push(c, reg),
            _ => {}
        }
        Vec::new()
    }

    /// Runs a `:` command line.
    pub fn run(&mut self, input: &str) -> Vec<Effect> {
        match command::parse(input) {
            Ok(None) => Vec::new(),
            Ok(Some(Command::Quit)) => {
                self.quit = true;
                Vec::new()
            }
            Ok(Some(Command::Context(_))) => {
                self.flash_info("switching contexts isn't available yet");
                Vec::new()
            }
            Ok(Some(Command::Resource { name, namespace })) => match self.open(&name, namespace) {
                Ok(effects) => effects,
                Err(e) => {
                    self.flash_error(e);
                    Vec::new()
                }
            },
            Err(e) => {
                self.flash_error(e);
                Vec::new()
            }
        }
    }

    /// Replaces the view stack with a table of `name`.
    fn open(&mut self, name: &str, namespace: Option<NsArg>) -> Result<Vec<Effect>, String> {
        let kind = self.registry.lookup(name).cloned().ok_or_else(|| format!("unknown resource {name:?}"))?;
        match namespace {
            Some(NsArg::All) => self.namespace = None,
            Some(NsArg::Named(ns)) => self.namespace = Some(ns),
            None => {}
        }
        let mut effects: Vec<Effect> = self.views.drain(..).map(|v| Effect::Unwatch(view_id(&v))).collect();
        effects.push(self.push_table(kind));
        Ok(effects)
    }

    fn push_table(&mut self, kind: ResourceKind) -> Effect {
        let id = self.next_view;
        self.next_view += 1;
        let namespace = if kind.namespaced { self.namespace.clone() } else { None };
        let columns = Arc::new(ColumnSet::for_kind(&kind));
        let params = WatchParams { namespace: namespace.clone(), label_selector: None };
        let effect = Effect::Watch { view: id, kind: Box::new(kind.clone()), params, columns: columns.clone() };
        self.views.push(View::Table(TableView { id, kind, namespace, model: TableModel::new(columns), error: None }));
        effect
    }

    fn back(&mut self) -> Vec<Effect> {
        if self.views.len() > 1 {
            let v = self.views.pop().expect("checked");
            return vec![Effect::Unwatch(view_id(&v))];
        }
        Vec::new()
    }
}

fn view_id(v: &View) -> ViewId {
    match v {
        View::Table(t) => t.id,
    }
}

#[cfg(test)]
mod tests;
