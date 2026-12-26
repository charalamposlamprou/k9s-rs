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
    /// The named skins, the default first.
    pub const NAMES: [&'static str; 4] = ["classic", "dark", "light", "high-contrast"];

    /// A named skin: `classic` (the default), `dark` (quieter), `light` (for
    /// a light terminal) or `high-contrast` (the 16 basic colours).
    pub fn named(name: &str) -> Option<Theme> {
        let i = Color::Indexed;
        let classic = Theme::default();
        Some(match name {
            "classic" | "default" => classic,
            "dark" => Theme {
                label: i(179),
                value: i(252),
                key: i(68),
                dim: i(240),
                border: i(239),
                title: i(110),
                namespace: i(139),
                ok: i(108),
                error: i(167),
                warn: i(179),
                done: i(242),
                cursor_bg: i(60),
                cursor_fg: i(255),
                logo: i(110),
                crumb_bg: i(60),
                crumb_current_bg: i(179),
                crumb_fg: i(234),
            },
            "light" => Theme {
                label: i(130),
                value: i(16),
                key: i(25),
                dim: i(244),
                border: i(25),
                title: i(30),
                namespace: i(127),
                ok: i(28),
                error: i(160),
                warn: i(130),
                done: i(244),
                cursor_bg: i(31),
                cursor_fg: Color::White,
                logo: i(130),
                crumb_bg: i(31),
                crumb_current_bg: i(130),
                crumb_fg: Color::White,
            },
            "high-contrast" => Theme {
                label: Color::Yellow,
                value: Color::White,
                key: Color::LightCyan,
                dim: Color::Gray,
                border: Color::White,
                title: Color::LightCyan,
                namespace: Color::LightMagenta,
                ok: Color::LightGreen,
                error: Color::LightRed,
                warn: Color::Yellow,
                done: Color::Gray,
                cursor_bg: Color::White,
                cursor_fg: Color::Black,
                logo: Color::Yellow,
                crumb_bg: Color::White,
                crumb_current_bg: Color::Yellow,
                crumb_fg: Color::Black,
            },
            _ => return None,
        })
    }

    /// Sets the colour called `name` (as in the config's `[skin]`). False
    /// for an unknown name.
    pub fn set(&mut self, name: &str, color: Color) -> bool {
        let slot = match name {
            "label" => &mut self.label,
            "value" => &mut self.value,
            "key" => &mut self.key,
            "dim" => &mut self.dim,
            "border" => &mut self.border,
            "title" => &mut self.title,
            "namespace" => &mut self.namespace,
            "ok" => &mut self.ok,
            "error" => &mut self.error,
            "warn" => &mut self.warn,
            "done" => &mut self.done,
            "cursor_bg" => &mut self.cursor_bg,
            "cursor_fg" => &mut self.cursor_fg,
            "logo" => &mut self.logo,
            "crumb_bg" => &mut self.crumb_bg,
            "crumb_current_bg" => &mut self.crumb_current_bg,
            "crumb_fg" => &mut self.crumb_fg,
            _ => return false,
        };
        *slot = color;
        true
    }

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
        Style::new().bg(self.cursor_bg).fg(self.cursor_fg).add_modifier(Modifier::BOLD)
    }
}
