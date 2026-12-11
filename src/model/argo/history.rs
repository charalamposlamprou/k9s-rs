//! An Application's deploy history, from its `status.history`: each
//! successful sync Argo CD recorded (the last 10 by default), and web links
//! to what each deployed. Nothing here talks to git or Argo CD.

use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde_json::Value;

use super::short_revision;
use crate::model::age;
use crate::model::row::{Row, RowRef};

/// The history view's columns; DEPLOYED is an age (its cell Unix seconds).
pub const HISTORY_COLUMNS: [&str; 5] = ["DEPLOYED", "REVISION", "BY", "TOOK", "SOURCE"];

/// One entry of `status.history`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deploy {
    pub id: i64,
    /// The first source's revision, in full.
    pub revision: String,
    /// How many more sources a multi-source app deployed.
    pub extra_sources: usize,
    /// When the sync finished, Unix seconds.
    pub deployed_at: Option<i64>,
    /// When it started, Unix seconds.
    pub started_at: Option<i64>,
    /// `automated`, the user who started it, or `-`.
    pub by: String,
    /// `<path or chart> @ <targetRevision>`, then `+N` for more sources.
    pub source: String,
    /// The first source's `repoURL`.
    pub repo_url: Option<String>,
    /// The first source is a Helm chart: its revision is the chart's version.
    pub chart: bool,
}

/// What `c`/`C` copy: a web link, or the revision itself and why there is no link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Url(String),
    Plain { text: String, why: String },
}

/// What `c` and `C` copy on a deploy's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployLinks {
    /// What changed: [`compare_link`].
    pub compare: Link,
    /// What it deployed: [`commit_link`].
    pub commit: Link,
}

/// The app's deploys, newest first (by `id`; Argo CD stores them oldest first).
pub fn app_history(app: &DynamicObject) -> Vec<Deploy> {
    let entries = app.data.pointer("/status/history").and_then(Value::as_array);
    let mut out: Vec<Deploy> = entries.into_iter().flatten().enumerate().map(|(i, e)| deploy(e, i)).collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.id));
    out
}

/// Entry `e`, at `index` in `status.history` (its id, when it has none).
fn deploy(e: &Value, index: usize) -> Deploy {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let at = |k: &str| e[k].as_str().and_then(|s| s.parse::<Timestamp>().ok()).map(|t| t.as_second());
    let revisions = e["revisions"].as_array().filter(|r| !r.is_empty());
    let sources = e["sources"].as_array().filter(|s| !s.is_empty());
    let revision = revisions.and_then(|r| r.first()).map_or_else(|| text(&e["revision"]), text);
    let first = sources.and_then(|s| s.first()).unwrap_or(&e["source"]);
    let extra_sources = sources.map_or(0, Vec::len).max(revisions.map_or(0, Vec::len)).saturating_sub(1);
    let by = match &e["initiatedBy"] {
        i if i["automated"].as_bool() == Some(true) => "automated".to_owned(),
        i => i["username"].as_str().filter(|u| !u.is_empty()).unwrap_or("-").to_owned(),
    };
    let chart = first["chart"].as_str().filter(|c| !c.is_empty());
    let what = chart
        .or_else(|| first["path"].as_str().filter(|p| !p.is_empty()))
        .map(str::to_owned)
        .or_else(|| first["repoURL"].as_str().filter(|r| !r.is_empty()).map(without_userinfo))
        .unwrap_or_else(|| "-".to_owned());
    let source = match first["targetRevision"].as_str().filter(|t| !t.is_empty()) {
        Some(t) => format!("{what} @ {t}"),
        None => what,
    };
    Deploy {
        id: e["id"].as_i64().unwrap_or(index as i64),
        revision,
        extra_sources,
        deployed_at: at("deployedAt"),
        started_at: at("deployStartedAt"),
        by,
        source: plus(source, extra_sources),
        repo_url: first["repoURL"].as_str().filter(|r| !r.is_empty()).map(Into::into),
        chart: chart.is_some(),
    }
}

/// `text`, then ` +N` for N more sources.
fn plus(text: String, extra: usize) -> String {
    if extra == 0 { text } else { format!("{text} +{extra}") }
}

/// A deploy's revision as the REVISION column shows it: a commit's first 7,
/// a tag or chart version as it is, then `+N` for more sources.
fn revision_cell(d: &Deploy) -> String {
    plus(short_revision(&d.revision).to_owned(), d.extra_sources)
}

/// The app's deploys as rows, newest first, cells as [`HISTORY_COLUMNS`];
/// the key is the entry's `id` (else its place), the name its REVISION cell,
/// with the links `c` and `C` copy. The newest is `current` when it is the
/// revision the app is synced to (a multi-source app's first); otherwise
/// none is: no guessing.
pub fn history_rows(app: &DynamicObject) -> Vec<RowRef> {
    let history = app_history(app);
    let synced = app
        .data
        .pointer("/status/sync/revisions/0")
        .or_else(|| app.data.pointer("/status/sync/revision"))
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty());
    let links: Vec<DeployLinks> = (0..history.len())
        .map(|i| DeployLinks { compare: compare_link(&history, i), commit: commit_link(&history[i]) })
        .collect();
    history
        .into_iter()
        .zip(links)
        .enumerate()
        .map(|(i, (d, links))| {
            let current = i == 0 && synced == Some(d.revision.as_str());
            let took = match (d.started_at, d.deployed_at) {
                (Some(start), Some(end)) => age::format(start, end.max(start), &mut age::AgeBuf::default()).to_owned(),
                _ => "-".to_owned(),
            };
            let deployed = d.deployed_at.map(|t| t.to_string()).unwrap_or_default();
            let revision = revision_cell(&d);
            RowRef::new(Row {
                key: d.id.to_string(),
                name: revision.clone(),
                cells: vec![deployed, revision, d.by, took, d.source].into(),
                deploy_links: Some(Box::new(links)),
                current,
                ..Row::default()
            })
        })
        .collect()
}

/// The deploy before `history[i]` (newest first) with a different revision:
/// re-syncs of the same one are skipped, as nothing changed. None for the
/// oldest, or when every earlier one is the same revision.
pub fn previous_change(history: &[Deploy], i: usize) -> Option<usize> {
    let rev = &history.get(i)?.revision;
    (i + 1..history.len()).find(|&j| history[j].revision != *rev)
}

/// What follows a URL's userinfo (`user:token@`): up to the last `@`, so a
/// token with a `/` in it never reads as the host or path.
fn after_userinfo(rest: &str) -> &str {
    rest.rsplit_once('@').map_or(rest, |(_, r)| r)
}

/// A repo URL without who it logs in as, to show.
fn without_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{}", after_userinfo(rest)),
        None => after_userinfo(url).to_owned(),
    }
}

/// A recognised repo: its web address (`https://host/org/repo`) and whether
/// it is a GitLab one.
struct Repo {
    web: String,
    gitlab: bool,
}

/// The repo `url` names, when its host is GitHub's or GitLab's (a host
/// containing `github` or `gitlab`, so their self-hosted ones too); else the
/// host, to say there is no link for it. Credentials are dropped, an SSH port
/// too (the web is on https), GitLab subgroups are kept.
fn repo(url: &str) -> Result<Repo, String> {
    let url = url.trim();
    let (web, host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let (host, path) = after_userinfo(rest).split_once('/').unwrap_or((after_userinfo(rest), ""));
        match scheme.to_ascii_lowercase().as_str() {
            "http" => ("http", host, path),
            "https" => ("https", host, path),
            // An SSH port isn't the web's.
            _ => ("https", host.split(':').next().unwrap_or(host), path),
        }
    } else {
        // scp-like: `git@host:org/repo`.
        let rest = url.rsplit_once('@').map_or(url, |(_, r)| r);
        let (host, path) = rest.split_once(':').unwrap_or((rest, ""));
        ("https", host, path)
    };
    let host = host.to_ascii_lowercase();
    let name = host.split(':').next().unwrap_or(&host).to_owned();
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (github, gitlab) = (name.contains("github"), name.contains("gitlab"));
    if !(github || gitlab) || name.is_empty() || path.split('/').filter(|s| !s.is_empty()).count() < 2 {
        return Err(if name.is_empty() { "this repo URL".to_owned() } else { name });
    }
    Ok(Repo { web: format!("{web}://{host}/{path}"), gitlab })
}

/// The repo a deploy's revision links into; else its revision and why there is no link.
fn linkable(d: &Deploy) -> Result<Repo, Link> {
    let plain = |why: &str| Link::Plain { text: d.revision.clone(), why: why.to_owned() };
    if d.chart {
        return Err(plain("no web link for a Helm chart"));
    }
    if d.revision.starts_with("sha256:") {
        return Err(plain("no web link for an OCI digest"));
    }
    if d.revision.is_empty() {
        return Err(plain("no revision recorded"));
    }
    let Some(url) = d.repo_url.as_deref() else { return Err(plain("no repo URL recorded")) };
    repo(url).map_err(|host| plain(&format!("no web link for {host}")))
}

/// The deploy's commit (or tag) on GitHub or GitLab; else its revision as it is.
pub fn commit_link(d: &Deploy) -> Link {
    match linkable(d) {
        Ok(r) if r.gitlab => Link::Url(format!("{}/-/commit/{}", r.web, d.revision)),
        Ok(r) => Link::Url(format!("{}/commit/{}", r.web, d.revision)),
        Err(plain) => plain,
    }
}

/// What changed in `history[i]`: the compare link from the previous
/// different revision, when both are in the same repo; else its commit link.
pub fn compare_link(history: &[Deploy], i: usize) -> Link {
    let Some(new) = history.get(i) else { return Link::Plain { text: String::new(), why: String::new() } };
    let Ok(to) = linkable(new) else { return commit_link(new) };
    let from = previous_change(history, i).map(|j| &history[j]);
    match from.map(|old| (old, linkable(old))) {
        Some((old, Ok(r))) if r.web == to.web => {
            let dash = if to.gitlab { "/-" } else { "" };
            Link::Url(format!("{}{dash}/compare/{}...{}", to.web, old.revision, new.revision))
        }
        _ => commit_link(new),
    }
}

/// `last deploy 12m ago at 75e500a (before: 3b2c1d0, 2h ago)`: the newest
/// deploy, and the previous different revision when there is one. None
/// without history.
pub fn last_deploy_line(app: &DynamicObject, now: i64) -> Option<String> {
    let history = app_history(app);
    let last = history.first()?;
    let ago = |d: &Deploy| d.deployed_at.map(|t| format!("{} ago", age::format(t, now, &mut age::AgeBuf::default())));
    let mut line = match ago(last) {
        Some(ago) => format!("last deploy {ago} at {}", revision_cell(last)),
        None => format!("last deploy at {}", revision_cell(last)),
    };
    if let Some(before) = previous_change(&history, 0).map(|j| &history[j]) {
        line.push_str(&match ago(before) {
            Some(ago) => format!(" (before: {}, {ago})", revision_cell(before)),
            None => format!(" (before: {})", revision_cell(before)),
        });
    }
    Some(line)
}

#[cfg(test)]
mod tests;
