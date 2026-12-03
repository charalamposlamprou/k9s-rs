//! The palette. Indexed colors, so it looks the same on any 256-color
//! terminal, on the terminal's own background.

use ratatui::style::{Color, Modifier, Style};

use crate::model::row::Health;

pub const ACCENT: Color = Color::Indexed(37); // teal
pub const WARN: Color = Color::Indexed(214); // amber
pub const ERROR: Color = Color::Indexed(167); // soft red
pub const DIM: Color = Color::Indexed(244); // grey

pub fn brand() -> Style {
    Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn label() -> Style {
    Style::new().fg(DIM)
}

pub fn value() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub fn key() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn border() -> Style {
    Style::new().fg(DIM)
}

pub fn title() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn warn() -> Style {
    Style::new().fg(WARN).add_modifier(Modifier::BOLD)
}

pub fn error() -> Style {
    Style::new().fg(ERROR)
}

/// The mark gutter and the `[n marked]` title.
pub fn marker() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn count() -> Style {
    Style::new().fg(WARN)
}

pub fn header() -> Style {
    Style::new().fg(DIM).add_modifier(Modifier::BOLD)
}

pub fn sort_arrow() -> Style {
    Style::new().fg(ACCENT)
}

pub fn selected() -> Style {
    Style::new().fg(Color::Black).bg(ACCENT)
}

pub fn health(h: Health) -> Style {
    match h {
        Health::Ok => Style::new(),
        Health::Warn => Style::new().fg(WARN),
        Health::Error => Style::new().fg(ERROR),
        Health::Done => Style::new().fg(DIM),
    }
}

pub fn ghost() -> Style {
    Style::new().fg(DIM)
}

pub fn filter() -> Style {
    Style::new().fg(ACCENT)
}

pub fn yaml_key() -> Style {
    Style::new().fg(ACCENT)
}

pub fn match_other() -> Style {
    Style::new().fg(Color::Black).bg(WARN)
}

pub fn match_current() -> Style {
    Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
}
