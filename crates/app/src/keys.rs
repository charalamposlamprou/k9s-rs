//! Keys as the app sees them, independent of the terminal library.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Code {
    /// A printable character; shift is folded in (`N`, `:`).
    Char(char),
    Enter,
    Esc,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: Code,
    pub ctrl: bool,
}

impl Key {
    pub fn new(code: Code) -> Self {
        Key { code, ctrl: false }
    }

    pub fn char(c: char) -> Self {
        Key::new(Code::Char(c))
    }

    pub fn ctrl(c: char) -> Self {
        Key {
            code: Code::Char(c),
            ctrl: true,
        }
    }
}
