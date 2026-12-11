//! Kubernetes quantities ("250m", "128Mi") as numbers.

/// The value of a quantity, or `None` if it isn't one.
pub fn parse(q: &str) -> Option<f64> {
    let q = q.trim();
    let split = q.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(q.len());
    let (num, suffix) = q.split_at(split);
    let n: f64 = num.parse().ok()?;
    let scale = match suffix {
        "" => 1.0,
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        "Ki" => 1024f64,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        "Pi" => 1024f64.powi(5),
        "Ei" => 1024f64.powi(6),
        exp => 10f64.powi(exp.strip_prefix(['e', 'E'])?.parse().ok()?),
    };
    Some(n * scale)
}

/// CPU in millicores, rounded up ("1500000n" is 2).
pub fn cpu_milli(q: &str) -> Option<u64> {
    // Millis are the unit, so scale first; the epsilon absorbs float noise
    // (0.25 cores is exactly 250, not 250.00000000000003).
    let milli = parse(q)? * 1000.0;
    (milli >= 0.0).then(|| (milli - 1e-6).ceil().max(0.0) as u64)
}

/// Memory (or any size) in bytes, rounded up.
pub fn bytes(q: &str) -> Option<u64> {
    let b = parse(q)?;
    (b >= 0.0).then(|| (b - 1e-6).ceil().max(0.0) as u64)
}

/// CPU as a table shows it: `250m`, and cores with a decimal from 1000m (`1.2`).
pub fn write_cpu(out: &mut String, milli: u64) {
    use std::fmt::Write;
    let _ = if milli < 1000 {
        write!(out, "{milli}m")
    } else {
        let tenths = (milli + 50) / 100;
        write!(out, "{}.{}", tenths / 10, tenths % 10)
    };
}

/// Memory as a table shows it: `128Mi`, `1.5Gi` from 1Gi, `1.5Ti` from 1Ti,
/// `512Ki` below 1Mi.
pub fn write_mem(out: &mut String, bytes: u64) {
    use std::fmt::Write;
    const KI: u64 = 1 << 10;
    const MI: u64 = 1 << 20;
    const GI: u64 = 1 << 30;
    const TI: u64 = 1 << 40;
    let _ = if bytes >= TI {
        let tenths = (bytes as u128 * 10 + TI as u128 / 2) / TI as u128;
        write!(out, "{}.{}Ti", tenths / 10, tenths % 10)
    } else if bytes >= GI {
        let tenths = (bytes as u128 * 10 + GI as u128 / 2) / GI as u128;
        write!(out, "{}.{}Gi", tenths / 10, tenths % 10)
    } else if bytes >= MI {
        write!(out, "{}Mi", bytes / MI)
    } else {
        write!(out, "{}Ki", bytes / KI)
    };
}

/// CPU as a spec writes it: whole cores bare (`64`), else as a table shows it (`250m`, `1.5`),
/// without a `.0` (8040m is `8`).
pub fn spec_cpu(milli: u64) -> String {
    if milli > 0 && milli.is_multiple_of(1000) {
        return (milli / 1000).to_string();
    }
    let mut s = String::new();
    write_cpu(&mut s, milli);
    s.replace(".0", "")
}

/// Memory as a spec writes it: as a table shows it without a `.0` (`512Gi`, `7.6Gi`, `32Mi`).
pub fn spec_mem(bytes: u64) -> String {
    let mut s = String::new();
    write_mem(&mut s, bytes);
    s.replace(".0", "")
}

/// `permille` (tenths of a percent) as a whole percent: `37%`.
pub fn write_percent(out: &mut String, permille: u64) {
    use std::fmt::Write;
    let _ = write!(out, "{}%", (permille + 5) / 10);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu() {
        assert_eq!(cpu_milli("250m"), Some(250));
        assert_eq!(cpu_milli("1"), Some(1000));
        assert_eq!(cpu_milli("0.5"), Some(500));
        assert_eq!(cpu_milli("1500000n"), Some(2));
        assert_eq!(cpu_milli("2500u"), Some(3));
        assert_eq!(cpu_milli("0"), Some(0));
        assert_eq!(cpu_milli("1.5m"), Some(2));
    }

    #[test]
    fn memory() {
        assert_eq!(bytes("128Mi"), Some(134_217_728));
        assert_eq!(bytes("1Gi"), Some(1_073_741_824));
        assert_eq!(bytes("1000k"), Some(1_000_000));
        assert_eq!(bytes("12345"), Some(12345));
        assert_eq!(bytes("1e3"), Some(1000));
    }

    #[test]
    fn junk_is_none() {
        assert_eq!(cpu_milli(""), None);
        assert_eq!(cpu_milli("abc"), None);
        assert_eq!(bytes("12Xi"), None);
    }

    #[test]
    fn usage_is_written_as_a_table_shows_it() {
        let cpu = |m| {
            let mut s = String::new();
            write_cpu(&mut s, m);
            s
        };
        let mem = |b| {
            let mut s = String::new();
            write_mem(&mut s, b);
            s
        };
        assert_eq!(
            [cpu(0), cpu(250), cpu(999), cpu(1000), cpu(1250), cpu(12_000)],
            ["0m", "250m", "999m", "1.0", "1.3", "12.0"]
        );
        assert_eq!(mem(512 * 1024), "512Ki");
        assert_eq!(mem(128 * 1024 * 1024), "128Mi");
        assert_eq!(mem(1536 * 1024 * 1024), "1.5Gi");
        assert_eq!(mem(1023 * 1024 * 1024), "1023Mi");
        assert_eq!(mem(1024 * 1024 * 1024), "1.0Gi");
        assert_eq!(mem(1 << 40), "1.0Ti");
        assert_eq!(mem(3 << 39), "1.5Ti");
        let mut s = String::new();
        write_percent(&mut s, 374);
        assert_eq!(s, "37%");
    }

    #[test]
    fn requests_and_limits_are_written_as_a_spec_would() {
        assert_eq!(
            [spec_cpu(0), spec_cpu(250), spec_cpu(1500), spec_cpu(8000), spec_cpu(64_000), spec_cpu(8040)],
            ["0m", "250m", "1.5", "8", "64", "8"]
        );
        assert_eq!(spec_mem(32 << 20), "32Mi");
        assert_eq!(spec_mem(512 << 30), "512Gi");
        assert_eq!(spec_mem(8_192_000_000), "7.6Gi");
        assert_eq!(spec_mem(10 << 30), "10Gi");
        assert_eq!(spec_mem(1 << 40), "1Ti");
    }
}
