//! Colours of the classic look, as 256-colour indexes. The terminal's own
//! background shows everywhere except the cursor row and the crumbs.

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub label: Color,
    pub value: Color,
    pub key: Color,
    pub dim: Color,
    pub border: Color,
    pub title: Color,
    pub namespace: Color,
    pub ok: Color,
    pub error: Color,
    pub warn: Color,
    pub done: Color,
    pub cursor_bg: Color,
    pub cursor_fg: Color,
    pub logo: Color,
    pub crumb_bg: Color,
    pub crumb_current_bg: Color,
    pub crumb_fg: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            label: Color::Indexed(214),
            value: Color::White,
            key: Color::Indexed(33),
            dim: Color::Indexed(243),
            border: Color::Indexed(33),
            title: Color::Indexed(44),
            namespace: Color::Indexed(170),
            ok: Color::Indexed(117),
            error: Color::Indexed(203),
            warn: Color::Indexed(214),
            done: Color::Indexed(243),
            cursor_bg: Color::Indexed(44),
            cursor_fg: Color::Black,
            logo: Color::Indexed(214),
            crumb_bg: Color::Indexed(44),
            crumb_current_bg: Color::Indexed(214),
            crumb_fg: Color::Black,
        }
    }
}

impl Theme {
    pub fn fg(color: Color) -> Style {
        Style::new().fg(color)
    }

    pub fn bold(color: Color) -> Style {
        Style::new().fg(color).add_modifier(Modifier::BOLD)
    }

    pub fn value(&self) -> Style {
        Theme::bold(self.value)
    }

    pub fn health(&self, health: model::health::Health) -> Style {
        use model::health::Health;
        Theme::fg(match health {
            Health::Ok => self.ok,
            Health::Warn => self.warn,
            Health::Error => self.error,
            Health::Done => self.done,
        })
    }

    pub fn cursor(&self) -> Style {
        Style::new()
            .bg(self.cursor_bg)
            .fg(self.cursor_fg)
            .add_modifier(Modifier::BOLD)
    }
}
