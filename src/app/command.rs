//! What `:` accepts.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsArg {
    All,
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Quit,
    /// `:ctx [name]`
    Context(Option<String>),
    /// `:explain`: what `X` does on the selected row.
    Explain,
    /// `:<resource> [namespace|all|-A] [/filter] [label=selector]`, in any order.
    Resource {
        name: String,
        namespace: Option<NsArg>,
        /// Row filter, as `/` would type it.
        filter: Option<String>,
        /// Label selector, as `/-l` would type it.
        labels: Option<String>,
    },
}

/// Words `:` completes besides resource names.
pub const KEYWORDS: &[&str] = &["ctx", "context", "contexts", "q", "quit", "explain"];

/// Splits on whitespace, but spaces inside parentheses do not split, and
/// `key in (a, b)` is one token (`key in (a,b)`).
fn tokenize(input: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let (mut depth, mut cur) = (0usize, String::new());
    for c in input.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            c if c.is_whitespace() && depth > 0 => {}
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    // `env in (a,b)`: glue the operator and its set to the key.
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let op = matches!(words.get(i + 1).map(String::as_str), Some("in" | "notin"))
            && words.get(i + 2).is_some_and(|w| w.starts_with('('));
        if op {
            out.push(format!("{} {} {}", words[i], words[i + 1], words[i + 2]));
            i += 3;
        } else {
            out.push(words[i].clone());
            i += 1;
        }
    }
    out
}

fn is_selector(token: &str) -> bool {
    token.contains('=') || token.contains(" in (") || token.contains(" notin (")
}

fn once<T>(slot: &mut Option<T>, value: T, what: &str, token: &str) -> Result<(), String> {
    match slot {
        None => {
            *slot = Some(value);
            Ok(())
        }
        Some(_) => Err(format!("two {what} given, second: {token}")),
    }
}

fn resource(name: String, args: &[String]) -> Result<Command, String> {
    let (mut namespace, mut filter, mut labels): (Option<NsArg>, Option<String>, Option<String>) = (None, None, None);
    for tok in args {
        if let Some(f) = tok.strip_prefix('/') {
            if f.is_empty() {
                return Err("empty filter after \"/\"".into());
            }
            once(&mut filter, f.to_owned(), "filters", tok)?;
        } else if is_selector(tok) {
            once(&mut labels, tok.clone(), "label selectors", tok)?;
        } else {
            let ns = match tok.as_str() {
                "all" | "-A" | "*" => NsArg::All,
                _ => NsArg::Named(tok.clone()),
            };
            if let Some(prev) = &namespace {
                let show = |n: &NsArg| match n {
                    NsArg::All => "all".to_owned(),
                    NsArg::Named(n) => n.clone(),
                };
                return Err(format!("two namespaces given: {}, {}", show(prev), show(&ns)));
            }
            namespace = Some(ns);
        }
    }
    Ok(Command::Resource { name, namespace, filter, labels })
}

pub fn parse(input: &str) -> Result<Option<Command>, String> {
    let tokens = tokenize(input);
    let Some((first, rest)) = tokens.split_first() else { return Ok(None) };
    let first = first.to_lowercase();
    let unexpected = |extra: &[String]| match extra.first() {
        Some(e) => Err(format!("unexpected {e:?}")),
        None => Ok(()),
    };
    let cmd = match first.as_str() {
        "q" | "q!" | "quit" | "exit" => {
            unexpected(rest)?;
            Command::Quit
        }
        "explain" => {
            unexpected(rest)?;
            Command::Explain
        }
        "ctx" | "context" | "contexts" => {
            unexpected(rest.get(1..).unwrap_or_default())?;
            Command::Context(rest.first().cloned())
        }
        _ => resource(first, rest)?,
    };
    Ok(Some(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(name: &str, namespace: Option<NsArg>) -> Result<Option<Command>, String> {
        Ok(Some(Command::Resource { name: name.into(), namespace, filter: None, labels: None }))
    }

    fn full(ns: Option<NsArg>, filter: Option<&str>, labels: Option<&str>) -> Result<Option<Command>, String> {
        Ok(Some(Command::Resource {
            name: "po".into(),
            namespace: ns,
            filter: filter.map(Into::into),
            labels: labels.map(Into::into),
        }))
    }

    #[test]
    fn arguments_in_any_order() {
        let want = full(Some(NsArg::Named("shop".into())), Some("web"), Some("app=web,tier!=db"));
        let parts = ["shop", "/web", "app=web,tier!=db"];
        for p in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let input = format!("po {} {} {}", parts[p[0]], parts[p[1]], parts[p[2]]);
            assert_eq!(parse(&input), want, "{input}");
        }
    }

    #[test]
    fn single_arguments() {
        assert_eq!(parse("po -A /x"), full(Some(NsArg::All), Some("x"), None));
        assert_eq!(parse("po /x"), full(None, Some("x"), None));
        assert_eq!(parse("po app=web"), full(None, None, Some("app=web")));
        assert_eq!(parse("po tier!=db"), full(None, None, Some("tier!=db")));
    }

    #[test]
    fn set_selectors_keep_their_parentheses_together() {
        assert_eq!(parse("po env in (a,b)"), full(None, None, Some("env in (a,b)")));
        assert_eq!(parse("po env in (a, b) shop"), full(Some(NsArg::Named("shop".into())), None, Some("env in (a,b)")));
        assert_eq!(parse("po /x env notin (a, b)"), full(None, Some("x"), Some("env notin (a,b)")));
    }

    #[test]
    fn duplicate_or_empty_arguments_are_errors() {
        assert_eq!(parse("po a b").unwrap_err(), "two namespaces given: a, b");
        assert!(parse("po all b").unwrap_err().contains("two namespaces"));
        assert!(parse("po /a /b").unwrap_err().contains("two filters"));
        assert!(parse("po a=b c=d").unwrap_err().contains("two label selectors"));
        assert!(parse("po /").is_err());
    }

    #[test]
    fn commands() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("  "), Ok(None));
        assert_eq!(parse("q"), Ok(Some(Command::Quit)));
        assert_eq!(parse("quit"), Ok(Some(Command::Quit)));
        assert_eq!(parse("explain"), Ok(Some(Command::Explain)));
        assert_eq!(parse(" EXPLAIN "), Ok(Some(Command::Explain)));
        assert_eq!(parse("ctx"), Ok(Some(Command::Context(None))));
        assert_eq!(parse("ctx kind-a"), Ok(Some(Command::Context(Some("kind-a".into())))));
        assert_eq!(parse("po"), res("po", None));
        assert_eq!(parse(" PODS  kube-system "), res("pods", Some(NsArg::Named("kube-system".into()))));
        assert_eq!(parse("deploy all"), res("deploy", Some(NsArg::All)));
        assert_eq!(parse("deploy -A"), res("deploy", Some(NsArg::All)));
    }

    #[test]
    fn too_many_words() {
        assert!(parse("ctx a b").is_err());
        assert!(parse("q now").is_err());
        assert!(parse("explain pods").is_err());
    }
}
