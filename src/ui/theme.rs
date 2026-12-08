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
    /// The context pill's background, by guessed environment. A guessed
    /// prod or staging uses the red or amber badge, so it matches a
    /// configured `badge = "prod"` or `"staging"`.
    pub env_dev: Color,
    /// Subtle: a context that says nothing about its environment.
    pub env_neutral: Color,
    /// Text on the dev pill.
    pub on_env: Color,
    /// Text on the neutral pill.
    pub on_env_neutral: Color,
    /// The container names before the lines of an all-containers log
    /// view, by container index (round): distinct, and clear of the
    /// warn and error colours.
    pub containers: [Color; 6],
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
            env_dev: Color::Indexed(114),     // green
            env_neutral: Color::Indexed(240), // grey
            on_env: Color::Black,
            on_env_neutral: Color::Indexed(255),
            // Sky blue, lavender, green, tan, pink, cyan.
            containers: [
                Color::Indexed(75),
                Color::Indexed(141),
                Color::Indexed(114),
                Color::Indexed(180),
                Color::Indexed(211),
                Color::Indexed(116),
            ],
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
            // Saturated enough to stand out on white, with white text.
            env_dev: Color::Indexed(28),
            env_neutral: Color::Indexed(247), // mid grey
            on_env: Color::Indexed(231),
            on_env_neutral: Color::Indexed(235),
            // Blue, magenta, green, brown, teal, slate.
            containers: [
                Color::Indexed(25),
                Color::Indexed(90),
                Color::Indexed(28),
                Color::Indexed(94),
                Color::Indexed(23),
                Color::Indexed(61),
            ],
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
            // Black reads on green; the TAG says the rest.
            env_dev: Color::LightGreen,
            env_neutral: Color::DarkGray,
            on_env: Color::Black,
            on_env_neutral: Color::White,
            containers: [
                Color::LightBlue,
                Color::LightMagenta,
                Color::LightGreen,
                Color::LightCyan,
                Color::White,
                Color::Magenta,
            ],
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
        Env::Prod => return badge(BadgeColor::Red),
        Env::Staging => return badge(BadgeColor::Amber),
        Env::Dev => (p.env_dev, p.on_env),
        Env::Neutral => (p.env_neutral, p.on_env_neutral),
        Env::Custom(color) => return badge(color),
    };
    Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
}

/// The header's namespace pill: bold in the accent, on no background, so
/// it never runs into a context pill, a neutral one included.
pub fn ns_pill() -> Style {
    Style::new().fg(current().accent).add_modifier(Modifier::BOLD)
}

/// `● live` in the header.
pub fn live() -> Style {
    Style::new().fg(current().accent)
}

/// A warning line's text: the warn colour, not bold.
pub fn warn_text() -> Style {
    Style::new().fg(current().warn)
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

/// The name before a line of an all-containers log view: container
/// `index`'s own colour.
pub fn container(index: u8) -> Style {
    let colors = current().containers;
    Style::new().fg(colors[usize::from(index) % colors.len()])
}

pub fn ghost() -> Style {
    Style::new().fg(current().dim)
}

pub fn filter() -> Style {
    Style::new().fg(current().accent)
}

/// A healthy state in a describe.
pub fn ok() -> Style {
    Style::new().fg(current().ok)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The RGB of an xterm-256 colour.
    fn rgb(c: Color) -> (u8, u8, u8) {
        let i = match c {
            Color::Indexed(i) => i,
            Color::Black => return (0, 0, 0),
            _ => panic!("{c:?} isn't an indexed colour"),
        };
        match i {
            16..=231 => {
                let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
                let n = i - 16;
                (level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            232..=255 => {
                let v = 8 + 10 * (i - 232);
                (v, v, v)
            }
            _ => panic!("{i} is a theme-dependent colour"),
        }
    }

    /// WCAG relative luminance.
    fn luminance(c: Color) -> f64 {
        let (r, g, b) = rgb(c);
        let lin = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn light_pills_read_on_their_colour_and_on_white() {
        let p = Palette::light();
        let white = Color::Indexed(231);
        let pills = [
            ("prod", p.badges[BadgeColor::Red as usize]),
            ("staging", p.badges[BadgeColor::Amber as usize]),
            ("green", p.badges[BadgeColor::Green as usize]),
            ("blue", p.badges[BadgeColor::Blue as usize]),
            ("dev", (p.env_dev, p.on_env)),
            ("neutral", (p.env_neutral, p.on_env_neutral)),
        ];
        for (name, (bg, fg)) in pills {
            assert!(contrast(bg, fg) >= 4.5, "{name}: text {:.2}:1", contrast(bg, fg));
            assert!(contrast(bg, white) >= 2.0, "{name}: pill against white {:.2}:1", contrast(bg, white));
        }
        // Light no longer reuses dark's pale green.
        assert_ne!(p.env_dev, Palette::dark().env_dev);
    }

    #[test]
    fn container_colours_are_distinct_and_read_on_their_background() {
        let black = Color::Indexed(16);
        let white = Color::Indexed(231);
        for (name, p, bg) in [("dark", Palette::dark(), black), ("light", Palette::light(), white)] {
            for (i, c) in p.containers.iter().enumerate() {
                assert!(contrast(*c, bg) >= 4.5, "{name} {i}: {:.2}:1", contrast(*c, bg));
                assert!(![p.warn, p.error].contains(c), "{name} {i}: not a warn or error colour");
                assert!(!p.containers[..i].contains(c), "{name} {i}: distinct");
            }
        }
        let hc = Palette::high_contrast();
        for (i, c) in hc.containers.iter().enumerate() {
            assert!(!hc.containers[..i].contains(c) && ![hc.warn, hc.error].contains(c), "high contrast {i}");
        }
    }
}
