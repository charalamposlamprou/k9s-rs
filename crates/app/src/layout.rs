//! The screen's fixed rows, shared by the app (to size table viewports) and
//! the renderer.

/// The header with the context block, hints and logo.
pub const HEADER_ROWS: u16 = 7;
/// The `:` or `/` prompt box under the header, when open.
pub const PROMPT_ROWS: u16 = 3;
/// The crumbs line at the bottom.
pub const CRUMB_ROWS: u16 = 1;

/// The rows around the body: the header, and the crumbs line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chrome {
    pub header: u16,
    pub crumbs: u16,
}

impl Chrome {
    pub const FULL: Chrome = Chrome { header: HEADER_ROWS, crumbs: CRUMB_ROWS };
    /// `ctrl-e`: no header.
    pub const COMPACT: Chrome = Chrome { header: 0, crumbs: CRUMB_ROWS };
    /// `F`: the view alone.
    pub const FULLSCREEN: Chrome = Chrome { header: 0, crumbs: 0 };
}

/// Rows inside the body box (between its top and bottom border).
pub fn body_inner_rows(height: u16, chrome: Chrome, prompt_open: bool) -> u16 {
    let prompt = if prompt_open { PROMPT_ROWS } else { 0 };
    height.saturating_sub(chrome.header + prompt + chrome.crumbs + 2)
}

/// Table rows on screen: the body less its header row.
pub fn table_rows(height: u16, chrome: Chrome, prompt_open: bool) -> usize {
    body_inner_rows(height, chrome, prompt_open).saturating_sub(1) as usize
}

/// A pulse tile: `Pods            48 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇ ✓43 ◐1 ✗2 ●2`.
pub const TILE_WIDTH: u16 = 54;
pub const TILE_GAP: u16 = 4;

/// Tiles side by side in the body box.
pub fn pulse_columns(width: u16) -> usize {
    let inner = width.saturating_sub(4);
    ((inner + TILE_GAP) / (TILE_WIDTH + TILE_GAP)).max(1) as usize
}

/// How wide each tile is drawn: the tiles share the body's width.
pub fn tile_width(width: u16) -> u16 {
    let inner = width.saturating_sub(4);
    let columns = pulse_columns(width) as u16;
    ((inner.saturating_sub(TILE_GAP * (columns - 1))) / columns).max(TILE_WIDTH)
}

/// Lines the tiles take.
pub fn pulse_tile_lines(width: u16, tiles: usize) -> u16 {
    tiles.div_ceil(pulse_columns(width)) as u16
}

/// Warning rows on screen: the body less the headline, the tiles, a blank
/// line, the heading and the table header.
pub fn pulse_warning_rows(width: u16, height: u16, chrome: Chrome, tiles: usize) -> usize {
    body_inner_rows(height, chrome, false).saturating_sub(pulse_tile_lines(width, tiles) + 4)
        as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulses_at_the_supported_sizes() {
        assert_eq!((pulse_columns(120), pulse_tile_lines(120, 8)), (2, 4));
        assert_eq!((pulse_columns(80), pulse_tile_lines(80, 8)), (1, 8));
        assert_eq!((tile_width(120), tile_width(80), tile_width(200)), (56, 76, 62));
        assert_eq!(pulse_warning_rows(120, 30, Chrome::FULL, 8), 12);
        assert_eq!(pulse_warning_rows(80, 24, Chrome::FULL, 8), 2);
    }

    #[test]
    fn compact_and_fullscreen_give_the_body_more_rows() {
        assert_eq!(body_inner_rows(24, Chrome::COMPACT, false), 21);
        assert_eq!(body_inner_rows(24, Chrome::FULLSCREEN, false), 22);
    }

    #[test]
    fn rows_at_the_supported_sizes() {
        assert_eq!(table_rows(30, Chrome::FULL, false), 19);
        assert_eq!(table_rows(24, Chrome::FULL, false), 13);
        assert_eq!(table_rows(24, Chrome::FULL, true), 10);
        assert_eq!(table_rows(5, Chrome::FULL, false), 0);
    }
}
