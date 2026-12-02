//! Keys to actions. Pure, so every binding is unit-tested. Text entry
//! (the `:` prompt) is handled by the prompt itself, not here.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    Command,
    Back,
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    Filter,
    SortName,
    SortAge,
    SortStatus,
    SortNamespace,
    /// 0 is all namespaces, 1-9 the remembered ones.
    Namespace(u8),
}

fn plain(key: &KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

/// Bindings that work everywhere, even while typing.
pub fn global(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Action::Quit),
        _ => None,
    }
}

/// Bindings in a resource table.
pub fn table(key: KeyEvent) -> Option<Action> {
    if let Some(a) = global(key) {
        return Some(a);
    }
    let ctrl = key.modifiers == KeyModifiers::CONTROL;
    let action = match key.code {
        KeyCode::Char('q') if plain(&key) => Action::Quit,
        KeyCode::Char(':') if plain(&key) => Action::Command,
        KeyCode::Esc => Action::Back,
        KeyCode::Up => Action::Up,
        KeyCode::Char('k') if plain(&key) => Action::Up,
        KeyCode::Down => Action::Down,
        KeyCode::Char('j') if plain(&key) => Action::Down,
        KeyCode::PageUp => Action::PageUp,
        KeyCode::Char('b') if ctrl => Action::PageUp,
        KeyCode::PageDown => Action::PageDown,
        KeyCode::Char('f') if ctrl => Action::PageDown,
        KeyCode::Home => Action::Top,
        KeyCode::Char('g') if plain(&key) => Action::Top,
        KeyCode::End => Action::Bottom,
        KeyCode::Char('G') if plain(&key) => Action::Bottom,
        KeyCode::Char('/') if plain(&key) => Action::Filter,
        KeyCode::Char('N') if plain(&key) => Action::SortName,
        KeyCode::Char('A') if plain(&key) => Action::SortAge,
        KeyCode::Char('S') if plain(&key) => Action::SortStatus,
        KeyCode::Char('P') if plain(&key) => Action::SortNamespace,
        KeyCode::Char(c @ '0'..='9') if plain(&key) => Action::Namespace(c as u8 - b'0'),
        _ => return None,
    };
    Some(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn quit_keys() {
        assert_eq!(table(k(KeyCode::Char('q'))), Some(Action::Quit));
        assert_eq!(table(ctrl('c')), Some(Action::Quit));
        assert_eq!(global(ctrl('c')), Some(Action::Quit));
        assert_eq!(global(k(KeyCode::Char('q'))), None, "q types a q in the prompt");
    }

    #[test]
    fn modified_keys_are_not_plain_ones() {
        assert_eq!(table(ctrl('q')), None);
        assert_eq!(table(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT)), None);
        assert_eq!(table(k(KeyCode::Char('c'))), None);
    }

    #[test]
    fn navigation() {
        assert_eq!(table(k(KeyCode::Char('j'))), Some(Action::Down));
        assert_eq!(table(k(KeyCode::Up)), Some(Action::Up));
        assert_eq!(table(ctrl('f')), Some(Action::PageDown));
        assert_eq!(table(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT)), Some(Action::Bottom));
        assert_eq!(table(k(KeyCode::Char(':'))), Some(Action::Command));
        assert_eq!(table(k(KeyCode::Esc)), Some(Action::Back));
    }

    #[test]
    fn filter_sort_namespaces() {
        let shift = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
        assert_eq!(table(k(KeyCode::Char('/'))), Some(Action::Filter));
        assert_eq!(table(shift('N')), Some(Action::SortName));
        assert_eq!(table(shift('A')), Some(Action::SortAge));
        assert_eq!(table(shift('S')), Some(Action::SortStatus));
        assert_eq!(table(shift('P')), Some(Action::SortNamespace));
        assert_eq!(table(k(KeyCode::Char('0'))), Some(Action::Namespace(0)));
        assert_eq!(table(k(KeyCode::Char('7'))), Some(Action::Namespace(7)));
        assert_eq!(table(ctrl('1')), None);
    }
}
