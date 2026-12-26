//! Draws the app. Reads the state only: every frame copies the strings of
//! the rows on screen and nothing more.

mod header;
pub mod theme;

use app::App;
use app::layout::HEADER_ROWS;
use ratatui::Frame;
use ratatui::layout::Rect;

pub use theme::Theme;

pub fn draw(frame: &mut Frame, app: &App, theme: &Theme) {
    let area = frame.area();
    let header = Rect {
        height: HEADER_ROWS.min(area.height),
        ..area
    };
    header::draw(frame, header, app, theme);
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
