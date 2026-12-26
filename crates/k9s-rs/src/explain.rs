//! `k9s-rs explain`: the `X` report on stdout, for scripts, CI and issues.

use std::io::{IsTerminal as _, Write as _};

use anyhow::{Context as _, Result, bail};
use cluster::Cluster;
use cluster::k8s::KubeCluster;
use model::feed::ObjectRef;
use model::kinds::Registry;

use crate::cli::{Cli, ColorWhen};

/// Prints the reports; the exit status: 0 nothing found, 1 findings, 2 an
/// error (said on stderr).
pub async fn run(cli: &Cli, target: Option<&str>, all: bool, color: ColorWhen) -> u8 {
    match explain(cli, target, all, color).await {
        Ok(findings) => u8::from(findings > 0),
        Err(e) => {
            crate::report(&format!("{e:#}"));
            2
        }
    }
}

async fn explain(cli: &Cli, target: Option<&str>, all: bool, color: ColorWhen) -> Result<usize> {
    let cluster = KubeCluster::connect(cli.context.as_deref(), cli.kubeconfig.as_deref()).await?;
    let namespace =
        cli.namespace.clone().unwrap_or_else(|| cluster.default_namespace().to_string());
    let registry =
        Registry::new(cluster.discover().await.context("discovering the cluster's kinds")?);
    let color = match color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => {
            std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
        }
    };
    let targets = if all {
        let names = cluster.pod_names(&namespace).await?;
        names
            .into_iter()
            .map(|name| ObjectRef { kind: "pods".into(), namespace: Some(namespace.clone()), name })
            .collect()
    } else {
        vec![object(&registry, target.unwrap_or_default(), &namespace)?]
    };
    let mut findings = 0;
    let mut out = std::io::stdout().lock();
    for (i, object) in targets.iter().enumerate() {
        let report = match cluster.explain(object).await {
            Ok(report) => report,
            // A pod deleted since the list is skipped.
            Err(_) if all => continue,
            Err(e) if format!("{e:#}").contains("NotFound") => {
                let ns = object.namespace.as_deref().map(|ns| format!(" in namespace {ns}"));
                bail!("{}/{} not found{}", object.kind, object.name, ns.unwrap_or_default());
            }
            Err(e) => return Err(e),
        };
        findings += report.findings;
        if i > 0 {
            writeln!(out)?;
        }
        for line in &report.lines {
            writeln!(out, "{}", if color { paint(line) } else { line.clone() })?;
        }
    }
    Ok(findings)
}

/// `deploy/web` or a bare pod name, as an object in `namespace` (unless
/// the kind is cluster-wide).
fn object(registry: &Registry, target: &str, namespace: &str) -> Result<ObjectRef> {
    let (kind, name) = target.split_once('/').unwrap_or(("pods", target));
    if name.is_empty() {
        bail!("no name in {target:?}: use kind/name, e.g. deploy/web");
    }
    let kind = registry.resolve(kind).with_context(|| format!("unknown kind {kind:?}"))?;
    Ok(ObjectRef {
        kind: kind.qualified(),
        namespace: kind.namespaced.then(|| namespace.to_string()),
        name: name.to_string(),
    })
}

/// The report's colours on a terminal: as the explain view has them.
fn paint(line: &str) -> String {
    const RED: &str = "\x1b[1;31m";
    const YELLOW: &str = "\x1b[1;33m";
    const DIM: &str = "\x1b[2m";
    const BOLD: &str = "\x1b[1m";
    const RESET: &str = "\x1b[0m";
    if let Some(rest) = line.strip_prefix("  ✗ ") {
        return format!("  {RED}✗{RESET} {rest}");
    }
    if let Some(rest) = line.strip_prefix("  ! ") {
        return format!("  {YELLOW}!{RESET} {rest}");
    }
    if line.starts_with("  i ") {
        return format!("{DIM}{line}{RESET}");
    }
    let heading = !line.is_empty() && !line.starts_with(' ') && line.ends_with(')');
    if line.starts_with("explain ") || heading {
        return format!("{BOLD}{line}{RESET}");
    }
    line.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::kinds::KindInfo;

    fn registry() -> Registry {
        let k =
            |group: &str, kind: &str, plural: &str, short: &[&str], namespaced: bool| KindInfo {
                group: group.into(),
                version: "v1".into(),
                kind: kind.into(),
                plural: plural.into(),
                short_names: short.iter().map(|s| s.to_string()).collect(),
                namespaced,
                verbs: vec!["list".into(), "watch".into()],
                subresources: vec![],
            };
        Registry::new(vec![
            k("", "Pod", "pods", &["po"], true),
            k("apps", "Deployment", "deployments", &["deploy"], true),
            k("", "Node", "nodes", &["no"], false),
        ])
    }

    #[test]
    fn targets_resolve_with_short_names_and_bare_pods() {
        let r = registry();
        let o = object(&r, "deploy/web", "shop").unwrap();
        assert_eq!(
            (o.kind.as_str(), o.namespace.as_deref(), o.name.as_str()),
            ("deployments.apps", Some("shop"), "web")
        );
        let o = object(&r, "web-1", "shop").unwrap();
        assert_eq!((o.kind.as_str(), o.name.as_str()), ("pods", "web-1"));
        let o = object(&r, "no/worker-1", "shop").unwrap();
        assert_eq!(o.namespace, None, "nodes are cluster-wide");
        assert!(object(&r, "bogus/x", "shop").unwrap_err().to_string().contains("unknown kind"));
        assert!(object(&r, "deploy/", "shop").is_err());
    }

    #[test]
    fn marks_are_coloured() {
        assert_eq!(paint("  ✗ boom"), "  \x1b[1;31m✗\x1b[0m boom");
        assert_eq!(paint("Containers (1)"), "\x1b[1mContainers (1)\x1b[0m");
        assert_eq!(paint("      detail"), "      detail");
    }
}
