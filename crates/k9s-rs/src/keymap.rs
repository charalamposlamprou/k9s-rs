//! crossterm keys to the app's keys.

use app::keys::{Code, Key};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

pub fn key(event: KeyEvent) -> Option<Key> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    let code = match event.code {
        KeyCode::Char(c) if ctrl => Code::Char(c.to_ascii_lowercase()),
        KeyCode::Char(c) => Code::Char(c),
        KeyCode::Enter => Code::Enter,
        KeyCode::Esc => Code::Esc,
        KeyCode::Tab => Code::Tab,
        KeyCode::Backspace => Code::Backspace,
        KeyCode::Up => Code::Up,
        KeyCode::Down => Code::Down,
        KeyCode::Left => Code::Left,
        KeyCode::Right => Code::Right,
        KeyCode::PageUp => Code::PageUp,
        KeyCode::PageDown => Code::PageDown,
        KeyCode::Home => Code::Home,
        KeyCode::End => Code::End,
        _ => return None,
    };
    Some(Key { code, ctrl })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn keys_map() {
        assert_eq!(key(ev(KeyCode::Char('j'), KeyModifiers::NONE)), Some(Key::char('j')));
        assert_eq!(key(ev(KeyCode::Char('N'), KeyModifiers::SHIFT)), Some(Key::char('N')));
        assert_eq!(key(ev(KeyCode::Char('Z'), KeyModifiers::CONTROL)), Some(Key::ctrl('z')));
        assert_eq!(key(ev(KeyCode::Esc, KeyModifiers::NONE)), Some(Key::new(Code::Esc)));
        assert_eq!(key(ev(KeyCode::F(1), KeyModifiers::NONE)), None);
        let mut release = ev(KeyCode::Char('j'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(key(release), None);
    }
}
