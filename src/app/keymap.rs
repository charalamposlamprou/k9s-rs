//! Keys to actions. Pure, so every binding is unit-tested.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
}

/// Bindings that work in every view.
pub fn global(key: KeyEvent) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('c') if ctrl => Some(Action::Quit),
        KeyCode::Char('q') if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => Some(Action::Quit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn quit_keys() {
        assert_eq!(global(k(KeyCode::Char('q'), KeyModifiers::NONE)), Some(Action::Quit));
        assert_eq!(global(k(KeyCode::Char('c'), KeyModifiers::CONTROL)), Some(Action::Quit));
    }

    #[test]
    fn modified_q_and_plain_c_do_nothing() {
        assert_eq!(global(k(KeyCode::Char('q'), KeyModifiers::CONTROL)), None);
        assert_eq!(global(k(KeyCode::Char('q'), KeyModifiers::ALT)), None);
        assert_eq!(global(k(KeyCode::Char('c'), KeyModifiers::NONE)), None);
    }
}
