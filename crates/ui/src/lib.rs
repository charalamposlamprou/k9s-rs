//! Draws the app. Reads the state only: every frame copies the strings of
//! the rows on screen and nothing more.

mod body;
mod crumbs;
mod header;
mod prompt;
pub mod theme;

use app::App;
use app::layout::{CRUMB_ROWS, HEADER_ROWS, PROMPT_ROWS};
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
    let prompt = if app.prompt.is_some() { PROMPT_ROWS } else { 0 };
    let top = HEADER_ROWS + prompt;
    if area.height <= top + CRUMB_ROWS {
        return;
    }
    let body = Rect {
        y: area.y + top,
        height: area.height - top - CRUMB_ROWS,
        ..area
    };
    body::draw(frame, body, app, theme);
    if prompt > 0 {
        let area = Rect {
            y: area.y + HEADER_ROWS,
            height: PROMPT_ROWS,
            ..area
        };
        prompt::draw(frame, area, body, app, theme);
    }
    let crumbs = Rect {
        y: area.bottom() - CRUMB_ROWS,
        height: CRUMB_ROWS,
        ..area
    };
    crumbs::draw(frame, crumbs, app, theme);
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
