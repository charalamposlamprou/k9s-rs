//! The JSONPath subset CRD printer columns use in practice:
//! `.spec.replicas`, `.status.items[0].name`, `.spec.ports[*].port`,
//! `.status.conditions[?(@.type=="Ready")].status`.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Field(String),
    Index(usize),
    All,
    /// `[?(@.a.b=="v")]`
    Filter(Vec<String>, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPath(Vec<Seg>);

impl JsonPath {
    pub fn parse(path: &str) -> Result<Self, String> {
        let p = path.trim().trim_start_matches('{').trim_end_matches('}');
        let p = p.strip_prefix('$').unwrap_or(p);
        let mut segs = Vec::new();
        let mut rest = p;
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix('.') {
                let end = r.find(['.', '[']).unwrap_or(r.len());
                if end == 0 {
                    return Err(format!("empty field in {path:?}"));
                }
                segs.push(Seg::Field(r[..end].to_owned()));
                rest = &r[end..];
            } else if let Some(r) = rest.strip_prefix('[') {
                let end = r.find(']').ok_or_else(|| format!("unclosed [ in {path:?}"))?;
                // A filter's value may itself contain ']'; look for ")]".
                let (inner, after) = if r.starts_with("?(") {
                    let close = r.find(")]").ok_or_else(|| format!("unclosed filter in {path:?}"))?;
                    (&r[..=close], &r[close + 2..])
                } else {
                    (&r[..end], &r[end + 1..])
                };
                segs.push(parse_bracket(inner).ok_or_else(|| format!("unsupported [{inner}] in {path:?}"))?);
                rest = after;
            } else {
                return Err(format!("unexpected {rest:?} in {path:?}"));
            }
        }
        Ok(Self(segs))
    }

    /// Every value the path reaches.
    pub fn eval<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut cur = vec![root];
        for seg in &self.0 {
            let mut next = Vec::new();
            for v in cur {
                match seg {
                    Seg::Field(f) => next.extend(v.get(f)),
                    Seg::Index(i) => next.extend(v.get(*i)),
                    Seg::All => match v {
                        Value::Array(a) => next.extend(a),
                        Value::Object(o) => next.extend(o.values()),
                        _ => {}
                    },
                    Seg::Filter(path, want) => {
                        if let Value::Array(a) = v {
                            next.extend(a.iter().filter(|item| {
                                let got = path.iter().try_fold(*item, |v, f| v.get(f));
                                got.is_some_and(|g| scalar(g) == *want)
                            }));
                        }
                    }
                }
            }
            cur = next;
        }
        cur
    }

    /// The values as kubectl prints them, comma-separated.
    pub fn text(&self, root: &Value) -> String {
        self.eval(root).into_iter().map(scalar).collect::<Vec<_>>().join(",")
    }
}

fn parse_bracket(inner: &str) -> Option<Seg> {
    if inner == "*" {
        return Some(Seg::All);
    }
    if let Ok(i) = inner.parse() {
        return Some(Seg::Index(i));
    }
    let expr = inner.strip_prefix("?(")?.strip_suffix(')')?;
    let (lhs, rhs) = expr.split_once("==")?;
    let path = lhs.trim().strip_prefix("@.")?.split('.').map(str::to_owned).collect();
    let rhs = rhs.trim();
    let value = rhs.trim_matches(|c| c == '"' || c == '\'').to_owned();
    Some(Seg::Filter(path, value))
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(path: &str, v: &Value) -> String {
        JsonPath::parse(path).unwrap().text(v)
    }

    #[test]
    fn fields_indexes_wildcards_filters() {
        let v = json!({
            "spec": {"replicas": 3, "ports": [{"port": 80}, {"port": 443}], "on": true},
            "status": {"conditions": [
                {"type": "Synced", "status": "True"},
                {"type": "Ready", "status": "False", "reason": "Waiting"}
            ]}
        });
        assert_eq!(text(".spec.replicas", &v), "3");
        assert_eq!(text(".spec.on", &v), "true");
        assert_eq!(text(".spec.ports[1].port", &v), "443");
        assert_eq!(text(".spec.ports[*].port", &v), "80,443");
        assert_eq!(text(r#".status.conditions[?(@.type=="Ready")].status"#, &v), "False");
        assert_eq!(text(".status.conditions[?(@.type=='Ready')].reason", &v), "Waiting");
        assert_eq!(text("{.spec.replicas}", &v), "3");
        assert_eq!(text(".spec.missing", &v), "");
        assert_eq!(text(".spec.ports[9].port", &v), "");
    }

    #[test]
    fn bad_paths_are_errors() {
        assert!(JsonPath::parse(".a[").is_err());
        assert!(JsonPath::parse(".a[?(@.x>1)]").is_err());
        assert!(JsonPath::parse("a.b").is_err());
        assert!(JsonPath::parse(".a..b").is_err());
    }
}
