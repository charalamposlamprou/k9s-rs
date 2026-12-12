//! `k9s-rs explain`: the explain view's report as text, without the TUI.
//! The same gathering and rules; the same layout, on stdout.

use std::io::Write;
use std::time::Duration;

use futures::StreamExt;

use crate::app::{ObjectRef, explain_title};
use crate::cli::ColorWhen;
use crate::cluster::{Cluster, ClusterError};
use crate::explain_gather::{ExplainKinds, gather};
use crate::model::explain::{Finding, Severity, explain, headline};
use crate::model::registry::{Registry, ResourceKind};
use crate::ui::explain::{INDENT, mark, wrap};

/// What to explain: one target, or every pod of `namespace`.
pub struct Request {
    pub target: Option<String>,
    pub all: bool,
    /// The namespace a namespaced target (and `--all`) is looked up in.
    pub namespace: String,
}

/// How a run went: whether any report had findings, and what failed.
#[derive(Debug, Default)]
pub struct Outcome {
    pub findings: bool,
    pub errors: Vec<String>,
}

impl Outcome {
    /// 2 on any error, else 1 when there are findings, else 0.
    pub fn exit_code(&self) -> i32 {
        match (self.errors.is_empty(), self.findings) {
            (false, _) => 2,
            (true, true) => 1,
            (true, false) => 0,
        }
    }
}

/// One report takes at most this long, as in the TUI.
const REPORT_TIMEOUT: Duration = Duration::from_secs(20);
/// Asking whether an object that failed to explain is gone takes at most this long.
const GONE_TIMEOUT: Duration = Duration::from_secs(5);
/// The cluster's kinds that take longer are done without: an Argo CD app
/// isn't looked up then.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);
/// Pods `--all` explains at the same time.
const PARALLEL: usize = 4;

/// `<kind>/<name>`, the kind any name the registry knows (`deploy`,
/// `Deployment`, `deployments`), or a bare name: a pod.
pub fn parse_target(registry: &Registry, target: &str) -> Result<(ResourceKind, String), String> {
    let bad = || format!("{target:?}: expected <kind>/<name> or a pod's name");
    let (kind, name) = target.split_once('/').unwrap_or(("pods", target));
    if kind.is_empty() || name.is_empty() || name.contains('/') {
        return Err(bad());
    }
    let kind = registry.lookup(kind).ok_or_else(|| format!("unknown kind {kind:?}"))?;
    Ok((kind.clone(), name.to_owned()))
}

/// Colour for `--color`: `auto` only on a terminal, and not with `NO_COLOR` set.
pub fn use_colour(when: ColorWhen, tty: bool, no_color: bool) -> bool {
    match when {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => tty && !no_color,
    }
}

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const HEADING: &str = "\x1b[1;36m";
const DIM: &str = "\x1b[2m";

/// A report as the explain view lays it out: the title line, the headline,
/// then each group's heading over its findings, a finding's mark and title
/// over its detail, indented. `width` wraps the details (a terminal's);
/// without it every detail line is one line. `colour` adds ANSI colours.
pub fn render(title: &str, headline: &str, findings: &[Finding], width: Option<usize>, colour: bool) -> String {
    let paint = |code: &str, text: &str| if colour { format!("{code}{text}{RESET}") } else { text.to_owned() };
    let mut out = format!("{}\n\n", paint(BOLD, title));
    if !headline.is_empty() {
        out.push_str(&format!("{}\n\n", paint(BOLD, headline)));
    }
    for (i, f) in findings.iter().enumerate() {
        let heading = f.group.heading();
        if !heading.is_empty() && (i == 0 || findings[i - 1].group != f.group) {
            out.push_str(&format!("{}\n", paint(HEADING, heading)));
        }
        let code = match f.severity {
            Severity::Error => "\x1b[31m",
            Severity::Warn => "\x1b[33m",
            Severity::Info => DIM,
        };
        out.push_str(&format!("{} {}\n", paint(code, mark(f.severity)), f.title));
        if f.detail.trim().is_empty() {
            continue;
        }
        let lines = match width {
            Some(w) => wrap(&f.detail, w.saturating_sub(INDENT)),
            None => f.detail.lines().map(|l| l.trim_end().to_owned()).collect(),
        };
        for l in lines {
            out.push_str(&format!("{}{l}\n", " ".repeat(INDENT)));
        }
    }
    out
}

/// Explains what `req` asks for and writes the reports to `out` as each is
/// ready (in order), with a blank line between. An object that can't be
/// explained is an error in the outcome; the others are still reported. With
/// `--all`, a pod deleted since the list is left out.
pub async fn run(
    cluster: &dyn Cluster,
    req: &Request,
    width: Option<usize>,
    colour: bool,
    now: i64,
    out: &mut dyn Write,
) -> Outcome {
    let mut outcome = Outcome::default();
    let builtin = Registry::builtin();
    // The cluster's kinds, once a target needed them (a CRD's, such as an Application).
    let mut discovered = None;
    let targets = match (&req.target, req.all) {
        (Some(t), _) => match resolve(cluster, &builtin, t).await {
            Ok((kind, name, kinds)) => {
                discovered = kinds;
                let namespace = kind.namespaced.then(|| req.namespace.clone());
                vec![ObjectRef { kind, namespace, name }]
            }
            Err(e) => {
                outcome.errors.push(e);
                return outcome;
            }
        },
        (None, _) => match all_pods(cluster, &builtin, &req.namespace).await {
            Ok(targets) => targets,
            Err(e) => {
                outcome.errors.push(e);
                return outcome;
            }
        },
    };
    // Whether Argo CD manages an object needs to know whether the cluster
    // serves Applications: the cluster's kinds, unless just pods are explained.
    if discovered.is_none() && targets.iter().any(|t| !t.kind.is("", "pods")) {
        discovered = match tokio::time::timeout(DISCOVER_TIMEOUT, cluster.discover()).await {
            Ok(Ok(kinds)) => Some(Registry::new(kinds)),
            _ => None,
        };
    }
    // A deep explain may need a CRD's kind too (an Application's Rollouts).
    let registry = ExplainKinds::from_registry(discovered.as_ref().unwrap_or(&builtin)).registry();
    let mut reports = futures::stream::iter(targets)
        .map(|target| {
            let registry = &registry;
            async move {
                let label = format!("{}/{}", target.kind.singular, target.name);
                let report = tokio::time::timeout(REPORT_TIMEOUT, gather(cluster, registry, &target, now))
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                // gather's error is text: whether the object is gone, ask again.
                let gone = report.is_err() && {
                    let get = cluster.get(&target.kind, target.namespace.as_deref(), &target.name);
                    matches!(tokio::time::timeout(GONE_TIMEOUT, get).await, Ok(Err(ClusterError::NotFound(_))))
                };
                (target, label, report, gone)
            }
        })
        .buffered(PARALLEL);
    let mut first = true;
    while let Some((target, label, report, gone)) = reports.next().await {
        let input = match report {
            Ok(input) => input,
            // Deleted since the list: nothing to explain.
            Err(_) if gone && req.all => continue,
            Err(_) if gone => {
                let place = target.namespace.as_deref().map(|ns| format!(" in namespace {ns}")).unwrap_or_default();
                outcome.errors.push(format!("{label} not found{place}"));
                continue;
            }
            Err(e) => {
                outcome.errors.push(format!("{label}: {e}"));
                continue;
            }
        };
        let findings = explain(&input);
        outcome.findings |= findings.iter().any(Finding::counts);
        let title = explain_title(&target.kind.singular, &target.name, &findings);
        if !first {
            let _ = writeln!(out);
        }
        first = false;
        let _ = out.write_all(render(&title, &headline(&input), &findings, width, colour).as_bytes());
        let _ = out.flush();
    }
    let _ = out.flush();
    outcome
}

/// The target's kind from the built-in kinds, else from the cluster's (a
/// CRD's), with the cluster's kinds when it asked for them.
async fn resolve(
    cluster: &dyn Cluster,
    builtin: &Registry,
    target: &str,
) -> Result<(ResourceKind, String, Option<Registry>), String> {
    match parse_target(builtin, target) {
        Ok((kind, name)) => Ok((kind, name, None)),
        Err(e) if e.starts_with("unknown kind") => match cluster.discover().await {
            Ok(kinds) => {
                let registry = Registry::new(kinds);
                let (kind, name) = parse_target(&registry, target)?;
                Ok((kind, name, Some(registry)))
            }
            Err(_) => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// Every pod of `namespace`, by name.
async fn all_pods(cluster: &dyn Cluster, registry: &Registry, namespace: &str) -> Result<Vec<ObjectRef>, String> {
    let kind = registry.lookup("pods").ok_or("pods are not served")?.clone();
    let pods = cluster
        .list(&kind, Some(namespace), None, None)
        .await
        .map_err(|e| format!("listing pods in {namespace}: {e}"))?;
    let mut names: Vec<String> = pods.into_iter().filter_map(|p| p.metadata.name).collect();
    names.sort();
    Ok(names
        .into_iter()
        .map(|name| ObjectRef { kind: kind.clone(), namespace: Some(namespace.to_owned()), name })
        .collect())
}

#[cfg(test)]
mod tests;
