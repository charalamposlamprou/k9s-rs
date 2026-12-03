//! Copying to the system clipboard: a command if one is installed, else the
//! terminal's OSC 52 escape.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Clipboard commands in preference order, with their arguments.
const TOOLS: &[(&str, &[&str])] = &[
    ("pbcopy", &[]),
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
];

/// The first of the known clipboard commands among `available`; none over
/// SSH, where it would fill the remote machine's clipboard and OSC 52 reaches
/// the one the user is looking at.
pub fn pick_clipboard(available: &[&str], ssh: bool) -> Option<&'static str> {
    if ssh {
        return None;
    }
    TOOLS.iter().map(|(n, _)| *n).find(|n| available.contains(n))
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The clipboard command installed here, with its arguments.
pub fn installed_tool() -> Option<(&'static str, &'static [&'static str])> {
    let available: Vec<&str> = TOOLS.iter().map(|(n, _)| *n).filter(|n| on_path(n)).collect();
    let ssh = ["SSH_TTY", "SSH_CONNECTION"].iter().any(|v| std::env::var_os(v).is_some());
    let tool = pick_clipboard(&available, ssh)?;
    TOOLS.iter().find(|(n, _)| *n == tool).copied()
}

/// The OSC 52 sequence that sets the terminal's clipboard; inside tmux it
/// goes through DCS passthrough, with the escapes doubled.
pub fn osc52(text: &str, tmux: bool) -> String {
    let osc = format!("\x1b]52;c;{}\x07", STANDARD.encode(text));
    if tmux { format!("\x1bPtmux;{}\x1b\\", osc.replace('\x1b', "\x1b\x1b")) } else { osc }
}

/// Runs `cmd` with `input` on stdin; kills it if it takes longer than
/// `timeout`.
pub fn run_with_timeout(cmd: &str, args: &[&str], input: &str, timeout: Duration) -> Result<(), String> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    // Written from a thread: a command that doesn't read can't block us.
    let stdin = child.stdin.take();
    let input = input.as_bytes().to_vec();
    std::thread::spawn(move || {
        if let Some(mut s) = stdin {
            let _ = s.write_all(&input);
        }
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().map_err(|e| format!("{cmd}: {e}"))? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => return Err(format!("{cmd} failed")),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{cmd} timed out"));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Writes the OSC 52 sequence to the terminal. Call it from the thread that
/// draws, between frames.
pub fn write_osc52(text: &str) -> Result<(), String> {
    let tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let mut out = std::io::stdout();
    out.write_all(osc52(text, tmux).as_bytes()).and_then(|()| out.flush()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_first_available_in_preference_order() {
        assert_eq!(pick_clipboard(&["xsel", "xclip"], false), Some("xclip"));
        assert_eq!(pick_clipboard(&["wl-copy", "pbcopy"], false), Some("pbcopy"));
        assert_eq!(pick_clipboard(&["ls"], false), None);
        assert_eq!(pick_clipboard(&[], false), None);
    }

    #[test]
    fn over_ssh_the_terminal_clipboard_is_used_instead_of_a_command() {
        assert_eq!(pick_clipboard(&["pbcopy", "xclip"], true), None);
        assert_eq!(pick_clipboard(&[], true), None);
    }

    #[test]
    fn osc52_is_base64_between_escape_and_bel() {
        assert_eq!(osc52("hi", false), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn osc52_in_tmux_is_wrapped_with_doubled_escapes() {
        assert_eq!(osc52("hi", true), "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\");
    }

    #[test]
    fn a_stalled_command_is_killed_at_the_timeout() {
        let start = Instant::now();
        let r = run_with_timeout("sleep", &["5"], "x", Duration::from_millis(200));
        assert_eq!(r, Err("sleep timed out".into()));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_command_that_finishes_is_ok_and_a_failing_one_is_not() {
        assert_eq!(run_with_timeout("cat", &[], "hi", Duration::from_secs(2)), Ok(()));
        assert!(run_with_timeout("false", &[], "", Duration::from_secs(2)).is_err());
        assert!(run_with_timeout("no-such-clipboard", &[], "", Duration::from_secs(2)).is_err());
    }
}
