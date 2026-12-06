//! Asks the terminal for its background color (OSC 11), for the `auto` skin.
//! Once, before the TUI starts: the reply must never reach the key reader.

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::terminal;

/// The question, then a DA1 request: every terminal answers DA1, in order,
/// so its reply means no OSC 11 answer is coming and we needn't wait.
const QUERY: &[u8] = b"\x1b]11;?\x07\x1b[c";

/// The longest we wait for the DA1 reply: only a terminal that answers
/// nothing at all waits this long. Not shorter: a reply that comes after
/// we stop would reach the key reader. Setting `skin` skips the question.
const CAP: Duration = Duration::from_secs(1);

/// Whether the terminal's background is dark; `None` when it can't be asked
/// or doesn't answer OSC 11 before its DA1 reply. The replies are read up
/// to the DA1 one (at most [`CAP`]) in raw mode, so a slow one (over SSH)
/// is still used, and neither echoed nor left for the key reader.
pub fn detect() -> Option<bool> {
    // The Linux console doesn't parse OSC and may print part of the query.
    if std::env::var("TERM").is_ok_and(|t| t == "dumb" || t == "linux") {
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
    let dark = ask();
    if !was_raw {
        let _ = terminal::disable_raw_mode();
    }
    tracing::info!(?dark, "terminal background");
    dark
}

fn ask() -> Option<bool> {
    let mut out = io::stdout();
    out.write_all(QUERY).ok()?;
    out.flush().ok()?;
    collect(Instant::now(), read_some)
}

/// Reads the replies to a query sent at `start`: `read` gets the deadline,
/// [`CAP`] after `start`, and returns what came before it (`None` if
/// nothing did). Stops at the DA1 reply.
fn collect(start: Instant, mut read: impl FnMut(Instant) -> Option<Vec<u8>>) -> Option<bool> {
    let mut reply = Reply::default();
    // Keys typed meanwhile are read and dropped with the replies: they
    // can't be told apart, and startup is short.
    while let Some(chunk) = read(start + CAP) {
        if reply.feed(&chunk) {
            break;
        }
    }
    reply.dark
}

/// What the replies read so far say.
#[derive(Debug, PartialEq, Eq)]
struct ScanState {
    /// From a complete OSC 11 reply.
    dark: Option<bool>,
    /// The DA1 reply is in: nothing more is coming.
    da1: bool,
}

fn scan(buf: &[u8]) -> ScanState {
    ScanState { dark: parse_osc11(buf), da1: has_da1(buf) }
}

/// The replies as they come in.
#[derive(Default)]
struct Reply {
    buf: Vec<u8>,
    /// From the first complete OSC 11 reply.
    dark: Option<bool>,
}

impl Reply {
    /// Adds a chunk; true once the DA1 reply is in, when reading stops.
    fn feed(&mut self, chunk: &[u8]) -> bool {
        self.buf.extend_from_slice(chunk);
        let state = scan(&self.buf);
        if self.dark.is_none() {
            self.dark = state.dark;
        }
        state.da1
    }
}

/// What stdin has before `deadline`; `None` if nothing came. A signal (a
/// resize) doesn't end the wait early.
fn read_some(deadline: Instant) -> Option<Vec<u8>> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut fds = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
        // Round up, so a sub-millisecond rest still waits.
        let wait_ms = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd, for the length given.
        let ready = unsafe { libc::poll(&mut fds, 1, wait_ms) };
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if ready <= 0 {
            return None;
        }
        let mut chunk = [0u8; 256];
        // SAFETY: reads at most `chunk.len()` bytes into `chunk`; poll said
        // stdin is readable, so this doesn't block.
        let n = unsafe { libc::read(libc::STDIN_FILENO, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 {
            return None;
        }
        return Some(chunk[..n as usize].to_vec());
    }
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

    /// Feeds `chunks`: what was decided, and how many chunks were read.
    fn feed(chunks: &[&[u8]]) -> (Option<bool>, bool, usize) {
        let mut reply = Reply::default();
        for (i, chunk) in chunks.iter().enumerate() {
            if reply.feed(chunk) {
                return (reply.dark, true, i + 1);
            }
        }
        (reply.dark, false, chunks.len())
    }

    #[test]
    fn scan_finds_each_reply() {
        let both = b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?62;22c";
        assert_eq!(scan(both), ScanState { dark: Some(false), da1: true });
        assert_eq!(scan(b"\x1b[?62;22c"), ScanState { dark: None, da1: true });
        assert_eq!(scan(b"\x1b]11;rgb:0/0/0\x07"), ScanState { dark: Some(true), da1: false });
        assert_eq!(scan(b""), ScanState { dark: None, da1: false });
    }

    #[test]
    fn osc11_then_da1_ends_at_da1() {
        let (dark, done, read) = feed(&[b"\x1b]11;rgb:0/0/0\x07\x1b[?62;22c", b"never read"]);
        assert_eq!((dark, done, read), (Some(true), true, 1));
    }

    #[test]
    fn da1_alone_ends_at_once() {
        assert_eq!(feed(&[b"\x1b[?62;22c", b"x"]), (None, true, 1));
    }

    #[test]
    fn replies_split_across_chunks() {
        let chunks: &[&[u8]] = &[b"\x1b]11;rgb:ff", b"ff/ffff/ffff\x1b", b"\\\x1b[?6", b"2;22c"];
        assert_eq!(feed(chunks), (Some(false), true, 4));
    }

    #[test]
    fn a_late_osc11_is_still_used() {
        // However slow (over SSH), an answer before DA1 counts: we read
        // until DA1 anyway.
        let chunks: &[&[u8]] = &[b"\x1b]11;rgb:ffff/ffff/ffff\x07", b"\x1b[?62;22c"];
        assert_eq!(feed(chunks), (Some(false), true, 2));
    }

    #[test]
    fn no_da1_keeps_waiting() {
        assert_eq!(feed(&[b"\x1b]11;rgb:0/0/0\x07", b"j"]), (Some(true), false, 2));
    }

    /// A terminal that sends `events`, each `(ms after the query, bytes)`:
    /// what [`collect`] decided, the deadlines it read with (after the
    /// `start` it was given), and the events it never read.
    fn run(events: &[(u64, &[u8])]) -> (Option<bool>, Vec<Duration>, usize) {
        let start = Instant::now();
        let mut queue: std::collections::VecDeque<_> = events.iter().copied().collect();
        let mut deadlines = Vec::new();
        let dark = collect(start, |deadline| {
            deadlines.push(deadline - start);
            let &(ms, chunk) = queue.front()?;
            // Honour the deadline, as `read_some` does.
            if start + Duration::from_millis(ms) > deadline {
                return None;
            }
            queue.pop_front();
            Some(chunk.to_vec())
        });
        (dark, deadlines, queue.len())
    }

    #[test]
    fn a_silent_terminal_waits_out_the_cap_as_dark() {
        let (dark, deadlines, _) = run(&[]);
        // One read, until start + CAP: 1 s, not less.
        assert_eq!(deadlines, vec![CAP]);
        assert_eq!(CAP, Duration::from_secs(1));
        // No answer: the caller's default, dark.
        assert_eq!(dark, None);
        assert!(dark.unwrap_or(true));
    }

    #[test]
    fn every_read_has_the_same_deadline_cap_after_the_query() {
        let events: &[(u64, &[u8])] = &[(10, b"\x1b]11;"), (20, b"rgb:0/0/0\x07"), (30, b"\x1b[?62;22c")];
        let (_, deadlines, _) = run(events);
        assert_eq!(deadlines, vec![CAP; 3]);
    }

    #[test]
    fn a_first_byte_at_300ms_then_da1_is_used() {
        // Over SSH: nothing at all for 300 ms, then the OSC 11 reply and DA1.
        let events: &[(u64, &[u8])] = &[(300, b"\x1b]11;rgb:ffff/ffff/ffff\x07"), (320, b"\x1b[?62;22c")];
        assert_eq!(run(events).0, Some(false));
    }

    #[test]
    fn reading_stops_after_the_da1_chunk() {
        let events: &[(u64, &[u8])] = &[(50, b"\x1b]11;rgb:0/0/0\x07"), (60, b"\x1b[?62;22c"), (70, b"j"), (80, b"k")];
        let (dark, deadlines, unread) = run(events);
        assert_eq!(dark, Some(true));
        assert_eq!(deadlines.len(), 2, "no read after DA1");
        assert_eq!(unread, 2);
    }

    #[test]
    fn a_reply_after_the_cap_is_not_read() {
        let (dark, deadlines, unread) = run(&[(1500, b"\x1b]11;rgb:0/0/0\x07\x1b[?62;22c")]);
        assert_eq!((dark, deadlines.len(), unread), (None, 1, 1));
    }

    #[test]
    fn da1_ends_the_wait() {
        assert!(has_da1(b"\x1b]11;rgb:0/0/0\x07\x1b[?62;22c"));
        assert!(has_da1(b"\x1b[?1;2c"));
        assert!(!has_da1(b"\x1b[?62;2"));
        assert!(!has_da1(b"\x1b]11;rgb:0/0/0\x07"));
    }
}
