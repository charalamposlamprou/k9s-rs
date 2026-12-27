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

/// Characters a line of text has: the body less its borders and the space
/// before the text.
pub fn text_width(width: u16) -> usize {
    width.saturating_sub(3) as usize
}

/// Table rows on screen: the body less its header row.
pub fn table_rows(height: u16, chrome: Chrome, prompt_open: bool) -> usize {
    body_inner_rows(height, chrome, prompt_open).saturating_sub(1) as usize
}

/// A pulse tile: `Pods            48 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇ ✓43 ◐1 ✗2 ●2`.
pub const TILE_WIDTH: u16 = 54;
const TILE_GAP: u16 = 4;
/// A dense one, without the bar and the zeros: `Pods          48 ✓43 ◐1 ✗2 ●2`.
const DENSE_WIDTH: u16 = 36;
const DENSE_GAP: u16 = 2;
/// Fewer warnings than this in sight, and the tiles go dense.
const MIN_WARNINGS: u16 = 3;
/// Body lines besides tiles and warnings: the headline, the nodes' use, a
/// blank line, the heading and the table header.
const PULSE_LINES: u16 = 5;

/// How Pulses fits the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PulseLayout {
    /// Tiles side by side, sharing the body's width.
    pub columns: usize,
    pub tile_width: u16,
    pub gap: u16,
    pub dense: bool,
    pub warning_rows: usize,
}

pub fn pulse_layout(width: u16, height: u16, chrome: Chrome, tiles: usize) -> PulseLayout {
    let body = body_inner_rows(height, chrome, false);
    let fit = |tile: u16, gap: u16, dense: bool| {
        let inner = width.saturating_sub(4);
        let columns = ((inner + gap) / (tile + gap)).max(1);
        let lines = tiles.div_ceil(columns as usize) as u16;
        PulseLayout {
            columns: columns as usize,
            tile_width: (inner.saturating_sub(gap * (columns - 1)) / columns).max(tile),
            gap,
            dense,
            warning_rows: body.saturating_sub(lines + PULSE_LINES) as usize,
        }
    };
    let roomy = fit(TILE_WIDTH, TILE_GAP, false);
    if roomy.warning_rows < MIN_WARNINGS as usize {
        fit(DENSE_WIDTH, DENSE_GAP, true)
    } else {
        roomy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulses_at_the_supported_sizes() {
        let l = pulse_layout(120, 30, Chrome::FULL, 10);
        assert_eq!((l.columns, l.tile_width, l.dense, l.warning_rows), (2, 56, false, 10));
        let l = pulse_layout(80, 24, Chrome::FULL, 10);
        assert_eq!((l.columns, l.tile_width, l.dense, l.warning_rows), (2, 37, true, 4));
        let l = pulse_layout(80, 24, Chrome::COMPACT, 10);
        assert_eq!((l.columns, l.tile_width, l.dense, l.warning_rows), (1, 76, false, 6));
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
