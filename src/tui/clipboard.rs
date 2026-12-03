//! Copying to the system clipboard: a command if one is installed, else the
//! terminal's OSC 52 escape.

use std::io::Write;
use std::process::{Command, Stdio};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Clipboard commands in preference order, with their arguments.
const TOOLS: &[(&str, &[&str])] = &[
    ("pbcopy", &[]),
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
];

/// The first of the known clipboard commands among `available`.
pub fn pick_clipboard(available: &[&str]) -> Option<&'static str> {
    TOOLS.iter().map(|(n, _)| *n).find(|n| available.contains(n))
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The OSC 52 sequence that sets the terminal's clipboard.
fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

fn pipe(tool: &str, args: &[&str], text: &str) -> Result<(), String> {
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{tool}: {e}"))?;
    let written = child.stdin.take().map(|mut s| s.write_all(text.as_bytes()));
    let status = child.wait().map_err(|e| format!("{tool}: {e}"))?;
    match (written, status.success()) {
        (Some(Err(e)), _) => Err(format!("{tool}: {e}")),
        (_, false) => Err(format!("{tool} failed")),
        _ => Ok(()),
    }
}

/// Copies `text`; returns the method used: a command's name, or `osc52`
/// (which the terminal may ignore).
pub fn copy(text: &str) -> Result<&'static str, String> {
    let available: Vec<&str> = TOOLS.iter().map(|(n, _)| *n).filter(|n| on_path(n)).collect();
    if let Some(tool) = pick_clipboard(&available) {
        let args = TOOLS.iter().find(|(n, _)| *n == tool).map_or(&[][..], |(_, a)| a);
        if pipe(tool, args, text).is_ok() {
            return Ok(tool);
        }
    }
    let mut out = std::io::stdout();
    out.write_all(osc52(text).as_bytes()).and_then(|()| out.flush()).map_err(|e| e.to_string())?;
    Ok("osc52")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_first_available_in_preference_order() {
        assert_eq!(pick_clipboard(&["xsel", "xclip"]), Some("xclip"));
        assert_eq!(pick_clipboard(&["wl-copy", "pbcopy"]), Some("pbcopy"));
        assert_eq!(pick_clipboard(&["ls"]), None);
        assert_eq!(pick_clipboard(&[]), None);
    }

    #[test]
    fn osc52_is_base64_between_escape_and_bel() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }
}
