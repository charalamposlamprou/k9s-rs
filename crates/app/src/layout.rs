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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_at_the_supported_sizes() {
        assert_eq!(table_rows(30, false), 19);
        assert_eq!(table_rows(24, false), 13);
        assert_eq!(table_rows(24, true), 10);
        assert_eq!(table_rows(5, false), 0);
    }
}
