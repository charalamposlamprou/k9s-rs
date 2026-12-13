//! What `:` accepts.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsArg {
    All,
    Named(String),
}

/// What `:can-i` asks about, when it is not the view's kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanIArgs {
    pub verb: String,
    /// As `:` takes it, or `pods/exec` for a subresource.
    pub resource: String,
    pub namespace: Option<NsArg>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Quit,
    /// `:ctx [name]`
    Context(Option<String>),
    /// `:explain`: what `X` does on the selected row.
    Explain,
    /// `:diff`: what `D` does: an Argo CD app's resource's drift.
    Diff,
    /// `:pf`: the running port-forwards.
    Forwards,
    /// `:config`: the settings in effect and where each comes from.
    Config,
    /// `:whatsnew` (or `:changelog`): the notes of each release.
    WhatsNew,
    /// `:skin [name]`
    Skin(Option<String>),
    /// `:can-i [<verb> <resource> [namespace|all|-A]]`: what the user may do.
    CanI(Option<CanIArgs>),
    /// `:xray <kind> [namespace|all|-A]`: one relations tree per object.
    Xray {
        kind: String,
        namespace: Option<NsArg>,
    },
    /// `:pulses [namespace|all|-A]` (or `:pulse`): how the cluster is doing, on one screen.
    Pulses(Option<NsArg>),
    /// `:helm [namespace|all|-A] [/filter]`: the Helm releases.
    Helm {
        namespace: Option<NsArg>,
        filter: Option<String>,
    },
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
pub const KEYWORDS: &[&str] = &[
    "ctx",
    "context",
    "contexts",
    "q",
    "quit",
    "explain",
    "diff",
    "pf",
    "skin",
    "config",
    "helm",
    "can-i",
    "whatsnew",
    "changelog",
    "xray",
    "pulses",
    "pulse",
];

/// Whether `word` is one of the commands above (not a resource name).
pub fn is_command_word(word: &str) -> bool {
    matches!(
        word.to_lowercase().as_str(),
        "q" | "q!"
            | "quit"
            | "exit"
            | "explain"
            | "diff"
            | "pf"
            | "portforward"
            | "portforwards"
            | "ctx"
            | "context"
            | "contexts"
            | "skin"
            | "config"
            | "helm"
            | "can-i"
            | "whatsnew"
            | "changelog"
            | "xray"
            | "pulses"
            | "pulse"
    )
}

/// Splits on whitespace, except inside the parentheses of `key in (a, b)` /
/// `key notin (a, b)` (with or without a space before the `(`), which are
/// one token (`key in (a,b)`) with the whitespace removed. Any other
/// parenthesis is an ordinary character.
fn tokenize(input: &str) -> Result<Vec<String>, String> {
    let mut words: Vec<String> = Vec::new();
    let (mut depth, mut cur) = (0usize, String::new());
    for c in input.chars() {
        match c {
            '(' if depth > 0 => {
                depth += 1;
                cur.push(c);
            }
            '(' => {
                // A set group follows `key in` / `key notin`, the key not being a filter.
                let (op, key) = if cur.is_empty() {
                    let n = words.len();
                    (n.checked_sub(1).map(|i| words[i].as_str()), n.checked_sub(2).map(|i| words[i].as_str()))
                } else {
                    (Some(cur.as_str()), words.last().map(String::as_str))
                };
                if matches!(op, Some("in" | "notin")) && key.is_some_and(|k| !k.starts_with('/')) {
                    if !cur.is_empty() {
                        words.push(std::mem::take(&mut cur));
                    }
                    depth = 1;
                }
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
    if depth > 0 {
        return Err("unbalanced parentheses".into());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    // `env in (a,b)`: glue the operator and its set to the key.
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let op = matches!(words.get(i + 1).map(String::as_str), Some("in" | "notin"))
            && !words[i].starts_with('/')
            && words.get(i + 2).is_some_and(|w| w.starts_with('('));
        if op {
            out.push(format!("{} {} {}", words[i], words[i + 1], words[i + 2]));
            i += 3;
        } else {
            out.push(words[i].clone());
            i += 1;
        }
    }
    Ok(out)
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

const XRAY_USAGE: &str = "usage: :xray <kind> [<namespace>|all]";

const CAN_I_USAGE: &str = "usage: :can-i [<verb> <resource> [<namespace>|all]]";

pub fn parse(input: &str) -> Result<Option<Command>, String> {
    let tokens = tokenize(input)?;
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
        "diff" => {
            unexpected(rest)?;
            Command::Diff
        }
        "config" => {
            unexpected(rest)?;
            Command::Config
        }
        "whatsnew" | "changelog" => {
            unexpected(rest)?;
            Command::WhatsNew
        }
        "pulses" | "pulse" => {
            unexpected(rest.get(1..).unwrap_or_default())?;
            Command::Pulses(rest.first().map(|ns| match ns.as_str() {
                "all" | "-A" | "*" => NsArg::All,
                _ => NsArg::Named(ns.clone()),
            }))
        }
        "pf" | "portforward" | "portforwards" => {
            unexpected(rest)?;
            Command::Forwards
        }
        "ctx" | "context" | "contexts" => {
            unexpected(rest.get(1..).unwrap_or_default())?;
            Command::Context(rest.first().cloned())
        }
        "skin" => {
            unexpected(rest.get(1..).unwrap_or_default())?;
            Command::Skin(rest.first().cloned())
        }
        "can-i" => match rest {
            [] => Command::CanI(None),
            [verb, resource] | [verb, resource, _] => {
                let namespace = rest.get(2).map(|ns| match ns.as_str() {
                    "all" | "-A" | "*" => NsArg::All,
                    _ => NsArg::Named(ns.clone()),
                });
                Command::CanI(Some(CanIArgs { verb: verb.to_lowercase(), resource: resource.clone(), namespace }))
            }
            _ => return Err(CAN_I_USAGE.into()),
        },
        "xray" => match rest {
            [kind] | [kind, _] => Command::Xray {
                kind: kind.to_lowercase(),
                namespace: rest.get(1).map(|ns| match ns.as_str() {
                    "all" | "-A" | "*" => NsArg::All,
                    _ => NsArg::Named(ns.clone()),
                }),
            },
            _ => return Err(XRAY_USAGE.into()),
        },
        "helm" => match resource(first, rest)? {
            Command::Resource { labels: Some(l), .. } => return Err(format!(":helm takes no label selector: {l}")),
            Command::Resource { namespace, filter, .. } => Command::Helm { namespace, filter },
            _ => unreachable!("resource() makes a Resource"),
        },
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
    fn unbalanced_parentheses_are_an_error() {
        assert_eq!(parse("po env in (a, b").unwrap_err(), "unbalanced parentheses");
        assert_eq!(parse("po env in(a,b /x").unwrap_err(), "unbalanced parentheses");
    }

    #[test]
    fn filters_keep_their_whitespace_and_parentheses() {
        assert!(parse("po /a (b c)").unwrap_err().contains("two namespaces"), "spaces still split outside a set");
        assert_eq!(parse("po /a(b"), full(None, Some("a(b"), None));
        assert_eq!(parse("po /a(b) shop"), full(Some(NsArg::Named("shop".into())), Some("a(b)"), None));
    }

    #[test]
    fn set_selectors_without_a_space_before_the_parenthesis() {
        assert_eq!(parse("po env in(a, b)"), full(None, None, Some("env in (a,b)")));
        assert_eq!(
            parse("po env notin(a,b) shop"),
            full(Some(NsArg::Named("shop".into())), None, Some("env notin (a,b)"))
        );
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
        assert_eq!(parse("diff"), Ok(Some(Command::Diff)));
        assert!(KEYWORDS.contains(&"diff") && is_command_word("DIFF"));
        assert_eq!(parse("whatsnew"), Ok(Some(Command::WhatsNew)));
        assert_eq!(parse("Changelog"), Ok(Some(Command::WhatsNew)));
        assert!(parse("whatsnew x").is_err());
        assert!(KEYWORDS.contains(&"whatsnew") && KEYWORDS.contains(&"changelog"));
        assert!(is_command_word("whatsnew") && is_command_word("changelog"));
        assert_eq!(parse("config"), Ok(Some(Command::Config)));
        assert!(parse("config x").is_err());
        assert_eq!(parse("pf"), Ok(Some(Command::Forwards)));
        assert_eq!(parse("portforwards"), Ok(Some(Command::Forwards)));
        assert_eq!(parse("ctx"), Ok(Some(Command::Context(None))));
        assert_eq!(parse("ctx kind-a"), Ok(Some(Command::Context(Some("kind-a".into())))));
        assert_eq!(parse("skin"), Ok(Some(Command::Skin(None))));
        assert_eq!(parse("skin light"), Ok(Some(Command::Skin(Some("light".into())))));
        assert_eq!(parse("po"), res("po", None));
        assert_eq!(parse(" PODS  kube-system "), res("pods", Some(NsArg::Named("kube-system".into()))));
        assert_eq!(parse("deploy all"), res("deploy", Some(NsArg::All)));
        assert_eq!(parse("deploy -A"), res("deploy", Some(NsArg::All)));
        assert_eq!(parse("helm"), Ok(Some(Command::Helm { namespace: None, filter: None })));
        assert_eq!(
            parse("helm -A /web"),
            Ok(Some(Command::Helm { namespace: Some(NsArg::All), filter: Some("web".into()) }))
        );
        assert_eq!(
            parse("helm shop"),
            Ok(Some(Command::Helm { namespace: Some(NsArg::Named("shop".into())), filter: None }))
        );
        assert!(parse("helm app=web").unwrap_err().contains("no label selector"));
    }

    #[test]
    fn too_many_words() {
        assert!(parse("ctx a b").is_err());
        assert!(parse("q now").is_err());
        assert!(parse("explain pods").is_err());
        assert!(parse("diff x").is_err());
        assert!(parse("pf all").is_err());
        assert!(parse("skin dark light").is_err());
    }

    #[test]
    fn can_i_alone_or_with_a_verb_a_resource_and_a_namespace() {
        let args = |verb: &str, resource: &str, namespace: Option<NsArg>| {
            Ok(Some(Command::CanI(Some(CanIArgs { verb: verb.into(), resource: resource.into(), namespace }))))
        };
        assert_eq!(parse("can-i"), Ok(Some(Command::CanI(None))));
        assert_eq!(parse("CAN-I"), Ok(Some(Command::CanI(None))));
        assert_eq!(parse("can-i delete pods"), args("delete", "pods", None));
        assert_eq!(parse("can-i get po shop"), args("get", "po", Some(NsArg::Named("shop".into()))));
        assert_eq!(parse("can-i list deploy all"), args("list", "deploy", Some(NsArg::All)));
        assert_eq!(parse("can-i list deploy -A"), args("list", "deploy", Some(NsArg::All)));
        assert!(parse("can-i delete").unwrap_err().contains("usage: :can-i"));
        assert!(parse("can-i a b c d").unwrap_err().contains("usage: :can-i"));
        assert!(KEYWORDS.contains(&"can-i") && is_command_word("can-i"));
    }

    #[test]
    fn pulses_and_pulse_take_a_namespace() {
        let named = |n: &str| Ok(Some(Command::Pulses(Some(NsArg::Named(n.into())))));
        assert_eq!(parse("pulses apps"), named("apps"));
        assert_eq!(parse("pulse all"), Ok(Some(Command::Pulses(Some(NsArg::All)))));
        assert_eq!(parse("pulses -A"), Ok(Some(Command::Pulses(Some(NsArg::All)))));
        assert!(parse("pulses a b").is_err());
        assert_eq!(parse("pulses"), Ok(Some(Command::Pulses(None))));
        assert_eq!(parse("Pulse"), Ok(Some(Command::Pulses(None))));
        assert!(KEYWORDS.contains(&"pulses") && KEYWORDS.contains(&"pulse"));
        assert!(is_command_word("pulses") && is_command_word("pulse"));
    }

    #[test]
    fn xray_takes_a_kind_and_maybe_a_namespace() {
        let xray = |kind: &str, namespace| Ok(Some(Command::Xray { kind: kind.into(), namespace }));
        assert_eq!(parse("xray rollouts apps"), xray("rollouts", Some(NsArg::Named("apps".into()))));
        assert_eq!(parse("xray Deploy"), xray("deploy", None));
        assert_eq!(parse("xray secrets -A"), xray("secrets", Some(NsArg::All)));
        assert_eq!(parse("xray cm all"), xray("cm", Some(NsArg::All)));
        assert!(parse("xray").unwrap_err().contains("usage: :xray"));
        assert!(parse("xray a b c").unwrap_err().contains("usage: :xray"));
        assert!(KEYWORDS.contains(&"xray") && is_command_word("xray"));
    }
}
