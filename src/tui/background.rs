//! Asks the terminal for its background color (OSC 11), for the `auto` skin.
//! Once, before the TUI starts: the reply must never reach the key reader.

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::terminal;

/// The question, then a DA1 request: every terminal answers DA1, in order,
/// so its reply means no OSC 11 answer is coming and we needn't wait.
const QUERY: &[u8] = b"\x1b]11;?\x07\x1b[c";

/// Whether the terminal's background is dark; `None` when it can't be asked
/// or doesn't answer within `timeout`.
pub fn detect(timeout: Duration) -> Option<bool> {
    if std::env::var("TERM").is_ok_and(|t| t == "dumb") {
        return None;
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    let was_raw = terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw {
        // Raw, so the reply isn't echoed and arrives without a newline.
        terminal::enable_raw_mode().ok()?;
    }
    let reply = ask(timeout);
    if !was_raw {
        let _ = terminal::disable_raw_mode();
    }
    let dark = parse_osc11(&reply?);
    tracing::info!(?dark, "terminal background");
    dark
}

fn ask(timeout: Duration) -> Option<Vec<u8>> {
    let mut out = io::stdout();
    out.write_all(QUERY).ok()?;
    out.flush().ok()?;
    let deadline = Instant::now() + timeout;
    let mut reply = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !read_some(&mut reply, left.as_millis().max(1) as i32) {
            break;
        }
        if has_da1(&reply) {
            break;
        }
    }
    // Whatever is already in flight (a reply that just missed the deadline)
    // goes too, so the key reader never sees it.
    while read_some(&mut reply, 0) {}
    Some(reply)
}

/// Appends what stdin has within `wait_ms`; false if nothing came.
fn read_some(buf: &mut Vec<u8>, wait_ms: i32) -> bool {
    let mut fds = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, for the length given.
    if unsafe { libc::poll(&mut fds, 1, wait_ms) } <= 0 {
        return false;
    }
    let mut chunk = [0u8; 256];
    // SAFETY: reads at most `chunk.len()` bytes into `chunk`; poll said
    // stdin is readable, so this doesn't block.
    let n = unsafe { libc::read(libc::STDIN_FILENO, chunk.as_mut_ptr().cast(), chunk.len()) };
    if n <= 0 {
        return false;
    }
    buf.extend_from_slice(&chunk[..n as usize]);
    true
}

/// A DA1 reply: `ESC [ ? <digits and ;> c`.
fn has_da1(buf: &[u8]) -> bool {
    buf.windows(3).enumerate().filter(|(_, w)| w == b"\x1b[?").any(|(i, _)| {
        let rest = &buf[i + 3..];
        let end = rest.iter().position(|b| !(b.is_ascii_digit() || *b == b';'));
        end.is_some_and(|e| rest[e] == b'c')
    })
}

/// Whether the background in an OSC 11 reply,
/// `ESC ] 11 ; rgb:RRRR/GGGG/BBBB` ended by BEL or `ESC \`, is dark (1 to
/// 4 hex digits a channel). Dark is a luminance (Rec. 709 weights over the
/// channels as sent) below one half. Anything else is `None`.
pub fn parse_osc11(reply: &[u8]) -> Option<bool> {
    const START: &[u8] = b"\x1b]11;rgb:";
    let at = reply.windows(START.len()).position(|w| w == START)?;
    let body = &reply[at + START.len()..];
    let end = body.iter().position(|&b| b == 0x07 || b == 0x1b)?;
    if body[end] == 0x1b && body.get(end + 1) != Some(&b'\\') {
        return None;
    }
    let body = std::str::from_utf8(&body[..end]).ok()?;
    let mut channels = body.split('/').map(|c| {
        if c.is_empty() || c.len() > 4 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let max = (1u32 << (4 * c.len())) - 1;
        Some(f64::from(u32::from_str_radix(c, 16).ok()?) / f64::from(max))
    });
    let (r, g, b) = (channels.next()??, channels.next()??, channels.next()??);
    if channels.next().is_some() {
        return None;
    }
    Some(0.2126 * r + 0.7152 * g + 0.0722 * b < 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_is_light_and_black_is_dark() {
        assert_eq!(parse_osc11(b"\x1b]11;rgb:ffff/ffff/ffff\x07"), Some(false));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:0000/0000/0000\x07"), Some(true));
    }

    #[test]
    fn short_channels_scale_to_the_same_range() {
        assert_eq!(parse_osc11(b"\x1b]11;rgb:fd/f6/e3\x07"), Some(false));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:1c/1c/1c\x07"), Some(true));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:f/f/f\x07"), Some(false));
        assert_eq!(parse_osc11(b"\x1b]11;rgb:282/2a2/363\x07"), Some(true));
        // Solarized light, 4 digits.
        assert_eq!(parse_osc11(b"\x1b]11;rgb:fdfd/f6f6/e3e3\x07"), Some(false));
    }

    #[test]
    fn either_terminator_and_noise_around_it() {
        assert_eq!(parse_osc11(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"), Some(false));
        // A key typed before the reply, and the DA1 reply after it.
        assert_eq!(parse_osc11(b"j\x1b]11;rgb:0000/0000/0000\x1b\\\x1b[?62;22c"), Some(true));
    }

    #[test]
    fn garbage_and_partial_replies_are_none() {
        for bad in [
            &b""[..],
            b"\x1b[?62;22c",
            b"\x1b]11;rgb:ffff/ffff/ffff",
            b"\x1b]11;rgb:ffff/ffff\x07",
            b"\x1b]11;rgb:ffff/ffff/ffff/ffff\x07",
            b"\x1b]11;rgb:fffff/ffff/ffff\x07",
            b"\x1b]11;rgb:gggg/ffff/ffff\x07",
            b"\x1b]11;rgb://\x07",
            b"\x1b]11;rgb:ffff/ffff/ffff\x1bx",
            b"\x1b]10;rgb:ffff/ffff/ffff\x07",
        ] {
            assert_eq!(parse_osc11(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn da1_ends_the_wait() {
        assert!(has_da1(b"\x1b]11;rgb:0/0/0\x07\x1b[?62;22c"));
        assert!(has_da1(b"\x1b[?1;2c"));
        assert!(!has_da1(b"\x1b[?62;2"));
        assert!(!has_da1(b"\x1b]11;rgb:0/0/0\x07"));
    }
}
