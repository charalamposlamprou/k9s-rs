//! Copying text: to the system clipboard, and with an OSC 52 escape so it
//! also lands in the local clipboard over SSH or inside tmux.

use std::io::Write;

use base64::Engine;

pub fn copy(text: &str) -> Result<(), String> {
    let osc = osc52(text);
    let written =
        std::io::stdout().write_all(osc.as_bytes()).and_then(|_| std::io::stdout().flush());
    let native = arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string()));
    match (native, written) {
        (Ok(()), _) | (_, Ok(())) => Ok(()),
        (Err(e), Err(_)) => Err(format!("copy failed: {e}")),
    }
}

/// The escape that asks the terminal to set its clipboard.
fn osc52(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("\x1b]52;c;{encoded}\x07")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_encodes_the_text() {
        assert_eq!(osc52("web-1"), "\x1b]52;c;d2ViLTE=\x07");
    }
}
