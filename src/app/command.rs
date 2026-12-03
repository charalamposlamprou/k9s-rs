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
    /// `:<resource> [namespace|all|-A]`
    Resource {
        name: String,
        namespace: Option<NsArg>,
    },
}

/// Words `:` completes besides resource names.
pub const KEYWORDS: &[&str] = &["ctx", "context", "contexts", "q", "quit", "explain"];

pub fn parse(input: &str) -> Result<Option<Command>, String> {
    let mut words = input.split_whitespace();
    let Some(first) = words.next() else { return Ok(None) };
    let arg = words.next().map(str::to_owned);
    if let Some(extra) = words.next() {
        return Err(format!("unexpected {extra:?}"));
    }
    let first = first.to_lowercase();
    let cmd = match first.as_str() {
        "q" | "q!" | "quit" | "exit" => match arg {
            None => Command::Quit,
            Some(a) => return Err(format!("unexpected {a:?}")),
        },
        "explain" => match arg {
            None => Command::Explain,
            Some(a) => return Err(format!("unexpected {a:?}")),
        },
        "ctx" | "context" | "contexts" => Command::Context(arg),
        _ => Command::Resource {
            name: first,
            namespace: arg.map(|a| match a.as_str() {
                "all" | "-A" | "*" => NsArg::All,
                _ => NsArg::Named(a),
            }),
        },
    };
    Ok(Some(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(name: &str, namespace: Option<NsArg>) -> Result<Option<Command>, String> {
        Ok(Some(Command::Resource { name: name.into(), namespace }))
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
        assert!(parse("po a b").is_err());
        assert!(parse("q now").is_err());
        assert!(parse("explain pods").is_err());
    }
}
