//! The palette. Indexed colors, so it looks the same on any 256-color
//! terminal, on the terminal's own background.
//!
//! The palette is chosen at runtime (`:skin`, the config): one for the
//! process, which a thread can override with [`with`]. Tests render with
//! `with`, so they never see another test's skin.

use std::cell::Cell;
use std::sync::RwLock;

use ratatui::style::{Color, Modifier, Style};

use crate::config::{BadgeColor, Skin};
use crate::model::identity::Env;
use crate::model::row::Health;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub accent: Color,
    pub warn: Color,
    pub error: Color,
    pub dim: Color,
    /// Text on an accent background (the brand, the selection, a match).
    pub on_accent: Color,
    /// Text on a warn background.
    pub on_warn: Color,
    /// Added to the selection and errors.
    pub emphasis: Modifier,
    /// A success flash.
    pub ok: Color,
    /// The cursor row's background: a subtle tint that every health colour
    /// and `cursor_fg` stay readable on. None: no tint (see `cursor_modifier`).
    pub cursor_bg: Option<Color>,
    /// The text of an Ok row under the cursor; other rows keep their
    /// health colour. Explicit where there is a tint, so it reads on it;
    /// `Reset` (the terminal's own) where there is none.
    pub cursor_fg: Color,
    /// Added to the cursor row.
    pub cursor_modifier: Modifier,
    /// The name of a row that just changed.
    pub changed: Color,
    /// Context badges, (background, text), by [`BadgeColor`]: red, amber,
    /// green, blue.
    pub badges: [(Color, Color); 4],
    /// The context pill's background, by guessed environment.
    pub env_prod: Color,
    pub env_staging: Color,
    pub env_dev: Color,
    /// Subtle: a context that says nothing about its environment.
    pub env_neutral: Color,
    /// Text on the prod, staging and dev pills.
    pub on_env: Color,
    /// Text on the neutral pill.
    pub on_env_neutral: Color,
    /// The namespace pill, (background, text).
    pub ns_pill: (Color, Color),
}

impl Palette {
    /// For a dark background.
    pub const fn dark() -> Self {
        Self {
            accent: Color::Indexed(37), // teal
            warn: Color::Indexed(214),  // amber
            error: Color::Indexed(167), // soft red
            dim: Color::Indexed(244),   // grey
            on_accent: Color::Black,
            on_warn: Color::Black,
            emphasis: Modifier::empty(),
            ok: Color::Indexed(71),               // green
            cursor_bg: Some(Color::Indexed(235)), // near-black grey
            cursor_fg: Color::Indexed(255),       // near-white
            cursor_modifier: Modifier::BOLD,
            changed: Color::Indexed(177), // violet
            badges: [
                (Color::Indexed(160), Color::Indexed(231)),
                (Color::Indexed(214), Color::Black),
                (Color::Indexed(28), Color::Indexed(231)),
                (Color::Indexed(25), Color::Indexed(231)),
            ],
            env_prod: Color::Indexed(203),    // red
            env_staging: Color::Indexed(214), // amber
            env_dev: Color::Indexed(114),     // green
            env_neutral: Color::Indexed(240), // grey
            on_env: Color::Black,
            on_env_neutral: Color::Indexed(255),
            ns_pill: (Color::Indexed(237), Color::Indexed(255)),
        }
    }

    /// For a light background: darker hues, white text on them.
    pub const fn light() -> Self {
        Self {
            accent: Color::Indexed(24), // deep blue-teal
            warn: Color::Indexed(130),  // burnt orange
            error: Color::Indexed(124), // dark red
            dim: Color::Indexed(241),   // dark grey
            on_accent: Color::Indexed(231),
            on_warn: Color::Indexed(231),
            emphasis: Modifier::empty(),
            ok: Color::Indexed(28),               // dark green
            cursor_bg: Some(Color::Indexed(254)), // pale grey
            cursor_fg: Color::Indexed(235),       // near-black
            cursor_modifier: Modifier::BOLD,
            changed: Color::Indexed(90), // dark magenta
            badges: [
                (Color::Indexed(160), Color::Indexed(231)),
                (Color::Indexed(172), Color::Black),
                (Color::Indexed(28), Color::Indexed(231)),
                (Color::Indexed(25), Color::Indexed(231)),
            ],
            env_prod: Color::Indexed(203),
            env_staging: Color::Indexed(214),
            env_dev: Color::Indexed(114),
            env_neutral: Color::Indexed(250), // light grey
            on_env: Color::Black,
            on_env_neutral: Color::Indexed(235),
            ns_pill: (Color::Indexed(254), Color::Indexed(235)),
        }
    }

    /// The 16 basic colors, which every terminal (and its theme) keeps
    /// readable, and bold where it matters.
    pub const fn high_contrast() -> Self {
        Self {
            accent: Color::LightCyan,
            warn: Color::LightYellow,
            error: Color::LightRed,
            dim: Color::Gray,
            on_accent: Color::Black,
            on_warn: Color::Black,
            emphasis: Modifier::BOLD,
            ok: Color::LightGreen,
            // No 16-color tint keeps red, yellow and grey text readable
            // everywhere, so the cursor is underlined instead.
            cursor_bg: None,
            // Untinted, so the terminal's own text colour reads on any background.
            cursor_fg: Color::Reset,
            cursor_modifier: Modifier::BOLD.union(Modifier::UNDERLINED),
            changed: Color::LightMagenta,
            badges: [
                (Color::Red, Color::White),
                (Color::Yellow, Color::Black),
                (Color::Green, Color::Black),
                (Color::Blue, Color::White),
            ],
            // Black reads on all three; the TAG says the rest.
            env_prod: Color::LightRed,
            env_staging: Color::LightYellow,
            env_dev: Color::LightGreen,
            env_neutral: Color::DarkGray,
            on_env: Color::Black,
            on_env_neutral: Color::White,
            ns_pill: (Color::White, Color::Black),
        }
    }

    /// `skin`'s palette; `auto` follows the background, dark if unknown.
    pub fn for_skin(skin: Skin, dark_background: bool) -> Self {
        match skin {
            Skin::Auto if dark_background => Self::dark(),
            Skin::Auto | Skin::Light => Self::light(),
            Skin::Dark => Self::dark(),
            Skin::HighContrast => Self::high_contrast(),
        }
    }
}

static PALETTE: RwLock<Palette> = RwLock::new(Palette::dark());

thread_local! {
    static OVERRIDE: Cell<Option<Palette>> = const { Cell::new(None) };
}

/// Sets the process's palette.
pub fn set(palette: Palette) {
    *PALETTE.write().unwrap_or_else(|e| e.into_inner()) = palette;
}

/// The palette in effect on this thread.
pub fn current() -> Palette {
    OVERRIDE.with(Cell::get).unwrap_or_else(|| *PALETTE.read().unwrap_or_else(|e| e.into_inner()))
}

/// Runs `f` with `palette` on this thread only.
pub fn with<R>(palette: Palette, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Palette>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.with(|o| o.set(self.0));
        }
    }
    let _restore = Restore(OVERRIDE.with(|o| o.replace(Some(palette))));
    f()
}

pub fn label() -> Style {
    Style::new().fg(current().dim)
}

pub fn value() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub fn key() -> Style {
    Style::new().fg(current().accent).add_modifier(Modifier::BOLD)
}

pub fn border() -> Style {
    Style::new().fg(current().dim)
}

pub fn title() -> Style {
    Style::new().fg(current().accent).add_modifier(Modifier::BOLD)
}

pub fn warn() -> Style {
    Style::new().fg(current().warn).add_modifier(Modifier::BOLD)
}

/// A success flash.
pub fn info() -> Style {
    Style::new().fg(current().ok).add_modifier(Modifier::BOLD)
}

/// A context badge: bold text on its colour.
pub fn badge(color: BadgeColor) -> Style {
    let (bg, fg) = current().badges[color as usize];
    Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
}

/// The header's context pill: bold, on its environment's colour.
pub fn env_pill(env: Env) -> Style {
    let p = current();
    let (bg, fg) = match env {
        Env::Prod => (p.env_prod, p.on_env),
        Env::Staging => (p.env_staging, p.on_env),
        Env::Dev => (p.env_dev, p.on_env),
        Env::Neutral => (p.env_neutral, p.on_env_neutral),
        Env::Custom(color) => return badge(color),
    };
    Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
}

/// The header's namespace pill: a neutral emphasis.
pub fn ns_pill() -> Style {
    let (bg, fg) = current().ns_pill;
    Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
}

/// `● live` in the header.
pub fn live() -> Style {
    Style::new().fg(current().accent)
}

pub fn error() -> Style {
    let p = current();
    Style::new().fg(p.error).add_modifier(p.emphasis)
}

/// The mark gutter and the `[n marked]` title.
pub fn marker() -> Style {
    Style::new().fg(current().accent).add_modifier(Modifier::BOLD)
}

pub fn count() -> Style {
    Style::new().fg(current().warn)
}

pub fn header() -> Style {
    Style::new().fg(current().dim).add_modifier(Modifier::BOLD)
}

pub fn sort_arrow() -> Style {
    Style::new().fg(current().accent)
}

/// A selected button or list entry (dialogs, explain), on the accent.
pub fn selected() -> Style {
    let p = current();
    Style::new().fg(p.on_accent).bg(p.accent).add_modifier(p.emphasis)
}

/// The cursor row in a table: its health colour (`cursor_fg` when Ok),
/// on the cursor tint if the palette has one, plus `cursor_modifier`.
pub fn cursor(h: Health) -> Style {
    let p = current();
    let style = match h {
        Health::Ok => Style::new().fg(p.cursor_fg),
        _ => health(h),
    };
    cursor_tint(style.add_modifier(p.cursor_modifier))
}

/// `style` on the cursor tint, if the palette has one.
pub fn cursor_tint(style: Style) -> Style {
    match current().cursor_bg {
        Some(bg) => style.bg(bg),
        None => style,
    }
}

/// The bar that marks the cursor row, at the table's left edge.
pub fn cursor_bar() -> Style {
    Style::new().fg(current().accent)
}

/// Patched onto the NAME cell of a row that just changed.
pub fn changed() -> Style {
    Style::new().fg(current().changed).add_modifier(Modifier::BOLD)
}

pub fn health(h: Health) -> Style {
    let p = current();
    match h {
        Health::Ok => Style::new(),
        Health::Warn => Style::new().fg(p.warn),
        Health::Error => Style::new().fg(p.error).add_modifier(p.emphasis),
        Health::Done => Style::new().fg(p.dim),
    }
}

pub fn ghost() -> Style {
    Style::new().fg(current().dim)
}

pub fn filter() -> Style {
    Style::new().fg(current().accent)
}

pub fn yaml_key() -> Style {
    Style::new().fg(current().accent)
}

pub fn match_other() -> Style {
    let p = current();
    Style::new().fg(p.on_warn).bg(p.warn)
}

pub fn match_current() -> Style {
    let p = current();
    Style::new().fg(p.on_accent).bg(p.accent).add_modifier(Modifier::BOLD)
}
