//! Draws the app. Reads the state only: every frame copies the strings of
//! the rows on screen and nothing more.

mod body;
mod crumbs;
mod dialog;
mod header;
mod logs;
mod prompt;
mod pulses;
mod text;
pub mod theme;
mod xray;

use app::App;
use app::layout::PROMPT_ROWS;
use ratatui::Frame;
use ratatui::layout::Rect;

pub use theme::Theme;

pub fn draw(frame: &mut Frame, app: &App, theme: &Theme) {
    let area = frame.area();
    let chrome = app.chrome();
    if chrome.header > 0 {
        let header = Rect { height: chrome.header.min(area.height), ..area };
        header::draw(frame, header, app, theme);
    }
    let prompt = if app.prompt.is_some() { PROMPT_ROWS } else { 0 };
    let top = chrome.header + prompt;
    if area.height <= top + chrome.crumbs {
        return;
    }
    let body = Rect { y: area.y + top, height: area.height - top - chrome.crumbs, ..area };
    body::draw(frame, body, app, theme);
    dialog::draw(frame, body, app, theme);
    if prompt > 0 {
        let area = Rect { y: area.y + chrome.header, height: PROMPT_ROWS, ..area };
        prompt::draw(frame, area, body, app, theme);
    }
    if chrome.crumbs > 0 {
        let crumbs = Rect { y: area.bottom() - chrome.crumbs, height: chrome.crumbs, ..area };
        crumbs::draw(frame, crumbs, app, theme);
    }
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
