//! The screen's fixed rows, shared by the app (to size table viewports) and
//! the renderer.

/// The header with the context block, hints and logo.
pub const HEADER_ROWS: u16 = 7;
/// The `:` or `/` prompt box under the header, when open.
pub const PROMPT_ROWS: u16 = 3;
/// The crumbs line at the bottom.
pub const CRUMB_ROWS: u16 = 1;

/// Rows inside the body box (between its top and bottom border).
pub fn body_inner_rows(height: u16, prompt_open: bool) -> u16 {
    let prompt = if prompt_open { PROMPT_ROWS } else { 0 };
    height.saturating_sub(HEADER_ROWS + prompt + CRUMB_ROWS + 2)
}

/// Table rows on screen: the body less its header row.
pub fn table_rows(height: u16, prompt_open: bool) -> usize {
    body_inner_rows(height, prompt_open).saturating_sub(1) as usize
}

/// A pulse tile: `Pods            48 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇ ✓43 ◐1 ✗2 ●2`.
pub const TILE_WIDTH: u16 = 54;
pub const TILE_GAP: u16 = 4;

/// Tiles side by side in the body box.
pub fn pulse_columns(width: u16) -> usize {
    let inner = width.saturating_sub(4);
    ((inner + TILE_GAP) / (TILE_WIDTH + TILE_GAP)).max(1) as usize
}

/// Lines the tiles take.
pub fn pulse_tile_lines(width: u16, tiles: usize) -> u16 {
    tiles.div_ceil(pulse_columns(width)) as u16
}

/// Warning rows on screen: the body less the tiles, a blank line, the
/// heading and the table header.
pub fn pulse_warning_rows(width: u16, height: u16, tiles: usize) -> usize {
    body_inner_rows(height, false).saturating_sub(pulse_tile_lines(width, tiles) + 3) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulses_at_the_supported_sizes() {
        assert_eq!((pulse_columns(120), pulse_tile_lines(120, 7)), (2, 4));
        assert_eq!((pulse_columns(80), pulse_tile_lines(80, 7)), (1, 7));
        assert_eq!(pulse_warning_rows(120, 30, 7), 13);
        assert_eq!(pulse_warning_rows(80, 24, 7), 4);
    }

    #[test]
    fn rows_at_the_supported_sizes() {
        assert_eq!(table_rows(30, false), 19);
        assert_eq!(table_rows(24, false), 13);
        assert_eq!(table_rows(24, true), 10);
        assert_eq!(table_rows(5, false), 0);
    }
}
