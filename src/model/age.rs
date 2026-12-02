//! Ages as `kubectl get` shows them ("45s", "3m12s", "5h", "12d"), formatted
//! without allocating, since every visible row's age is drawn every frame.

use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A fixed-size buffer an age is written into.
#[derive(Default)]
pub struct AgeBuf {
    buf: [u8; 16],
    len: usize,
}

impl AgeBuf {
    pub fn as_str(&self) -> &str {
        // Only ASCII is ever written.
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for AgeBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len + s.len();
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Formats the time between `created` and `now`, both in Unix seconds.
pub fn format(created: i64, now: i64, out: &mut AgeBuf) -> &str {
    out.len = 0;
    let secs = now - created;
    let _ = if secs < 0 { write!(out, "0s") } else { write_secs(secs, out) };
    out.as_str()
}

fn write_secs(s: i64, out: &mut AgeBuf) -> std::fmt::Result {
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    let pair = |out: &mut AgeBuf, a: i64, ua: &str, b: i64, ub: &str| {
        if b == 0 { write!(out, "{a}{ua}") } else { write!(out, "{a}{ua}{b}{ub}") }
    };
    if s < 120 {
        write!(out, "{s}s")
    } else if m < 10 {
        pair(out, m, "m", s % 60, "s")
    } else if h < 3 {
        write!(out, "{m}m")
    } else if h < 8 {
        pair(out, h, "h", m % 60, "m")
    } else if h < 48 {
        write!(out, "{h}h")
    } else if h < 24 * 8 {
        pair(out, d, "d", h % 24, "h")
    } else if d < 365 * 2 {
        write!(out, "{d}d")
    } else if d < 365 * 8 {
        pair(out, d / 365, "y", d % 365, "d")
    } else {
        write!(out, "{}y", d / 365)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn age(secs: i64) -> String {
        format(1_000_000_000, 1_000_000_000 + secs, &mut AgeBuf::default()).to_owned()
    }

    #[test]
    fn ages() {
        let (m, h, d) = (60, 3600, 86400);
        let cases = [
            (-5, "0s"),
            (0, "0s"),
            (45, "45s"),
            (119, "119s"),
            (2 * m, "2m"),
            (3 * m + 12, "3m12s"),
            (10 * m + 5, "10m"),
            (2 * h + 59 * m, "179m"),
            (3 * h, "3h"),
            (5 * h + 7 * m, "5h7m"),
            (8 * h + 30 * m, "8h"),
            (47 * h, "47h"),
            (2 * d + 3 * h, "2d3h"),
            (7 * d, "7d"),
            (8 * d + 5 * h, "8d"),
            (400 * d, "400d"),
            (3 * 365 * d + 10 * d, "3y10d"),
            (9 * 365 * d, "9y"),
        ];
        for (secs, want) in cases {
            assert_eq!(age(secs), want, "{secs}s");
        }
    }
}
