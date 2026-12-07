//! Kubernetes quantities ("250m", "128Mi") as numbers.

/// The value of a quantity, or `None` if it isn't one.
fn parse(q: &str) -> Option<f64> {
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
}
