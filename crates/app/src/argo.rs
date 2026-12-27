//! Argo CD Applications: the resources an app manages, opened from it.

use model::feed::{AppResource, AppResources, ArgoDeploy, ObjectRef};
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::actions::{Action, Dialog};
use crate::{App, ContainerUse, Effect, Id, Source, TableView, TextKind, View};

impl App {
    /// `enter` on an app in the Applications table.
    pub(crate) fn open_app_resources_row(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        let app = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        self.open_app_resources(app)
    }

    pub(crate) fn open_app_resources(&mut self, app: ObjectRef) -> Vec<Effect> {
        let id = self.next_id();
        let columns = ["KIND", "NAMESPACE", "NAME", "SYNC", "HEALTH", "MESSAGE"];
        self.stack.push(View::Table(TableView {
            source: Source::AppResources {
                app: app.clone(),
                id,
                resources: AppResources { resources: vec![], remote: None },
            },
            table: Table::new(columns.map(String::from).to_vec()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
        vec![Effect::AppResources { id, app }]
    }

    /// Every few seconds, the resources on top again.
    pub(crate) fn refresh_app_resources(&self) -> Option<Effect> {
        match self.stack.last() {
            Some(View::Table(TableView {
                source: Source::AppResources { app, id, .. }, ..
            })) => Some(Effect::AppResources { id: *id, app: app.clone() }),
            Some(View::Table(TableView { source: Source::AppHistory { app, id, .. }, .. })) => {
                Some(Effect::AppHistory { id: *id, app: app.clone() })
            }
            _ => None,
        }
    }

    /// `h` on an app: its deploys, newest first.
    pub(crate) fn open_app_history(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let kind = match view.kind() {
            Some(k) => k.qualified(),
            None => "applications.argoproj.io".into(),
        };
        let app = ObjectRef { kind, namespace: row.namespace.clone(), name: row.name.clone() };
        let id = self.next_id();
        let columns = ["DEPLOYED", "REVISION", "BY", "TOOK", "SOURCE"];
        self.stack.push(View::Table(TableView {
            source: Source::AppHistory { app: app.clone(), id, deploys: vec![] },
            table: Table::new(columns.map(String::from).to_vec()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
        vec![Effect::AppHistory { id, app }]
    }

    pub(crate) fn app_history_event(&mut self, id: Id, result: Result<Vec<ArgoDeploy>, String>) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(&t.source, Source::AppHistory { id: i, .. } if *i == id) => {
                Some(t)
            }
            _ => None,
        }) else {
            return;
        };
        view.loading = false;
        let deploys = match result {
            Ok(deploys) => deploys,
            Err(e) => {
                view.stale = Some(e);
                return;
            }
        };
        view.stale = None;
        let rows: Vec<Row> = deploys
            .iter()
            .map(|d| {
                let first = d.revisions.first().map(|r| short(r)).unwrap_or_else(|| "-".into());
                let more = if d.revisions.len() > 1 {
                    format!(" +{}", d.revisions.len() - 1)
                } else {
                    String::new()
                };
                let mark = if d.synced { "◆ " } else { "" };
                let took = d.took.map(|t| format!("{t}s")).unwrap_or_else(|| "-".into());
                let id = format!("{:06}", d.id);
                let cells = vec![
                    String::new(),
                    format!("{mark}{first}{more}"),
                    d.by.clone(),
                    took,
                    d.source.clone(),
                ];
                let mut row = Row::new(id.clone(), None, id, cells);
                row.created = d.deployed;
                row
            })
            .collect();
        let selected = view.table.selected().map(|r| r.uid.clone());
        view.table.clear();
        view.table.apply(rows, &[]);
        // Newest first: by DEPLOYED, youngest first.
        if view.table.sort().is_none() {
            view.table.sort_by(0);
        }
        match selected {
            Some(uid) => view.table.select(&uid),
            None => view.table.top(),
        }
        if let Source::AppHistory { deploys: kept, .. } = &mut view.source {
            *kept = deploys;
        }
    }

    /// `c`: the compare link from the previous deploy of another revision;
    /// `C` (or the oldest): the commit link. The revision where there is no
    /// web link, saying why.
    pub(crate) fn copy_deploy_link(&mut self, commit: bool) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::AppHistory { deploys, .. } = &view.source else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let Some(at) = deploys.iter().position(|d| format!("{:06}", d.id) == row.uid) else {
            return vec![];
        };
        let deploy = deploys[at].clone();
        let revision = deploy.revisions.first().cloned().unwrap_or_default();
        let before = deploys[at + 1..]
            .iter()
            .find(|d| d.revisions.first() != Some(&revision))
            .filter(|d| d.repo == deploy.repo)
            .and_then(|d| d.revisions.first().cloned());
        let why = if deploy.chart || revision.starts_with("sha256:") {
            Err("a chart version or digest: no web link".to_string())
        } else {
            web_repo(&deploy.repo)
        };
        let repo = match why {
            Ok(repo) => repo,
            Err(why) => {
                self.flash_info(format!("Copied revision {revision} ({why})"));
                return vec![Effect::Copy(revision)];
            }
        };
        let (link, what) = match before {
            Some(old) if !commit => (repo.compare(&old, &revision), "compare link"),
            _ => (repo.commit(&revision), "commit link"),
        };
        self.flash_info(format!("Copied the {what}"));
        vec![Effect::Copy(link)]
    }

    pub(crate) fn app_resources_event(&mut self, id: Id, result: Result<AppResources, String>) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(&t.source, Source::AppResources { id: i, .. } if *i == id) => Some(t),
            _ => None,
        }) else {
            return;
        };
        view.loading = false;
        let fresh = match result {
            Ok(fresh) => fresh,
            Err(e) => {
                view.stale = Some(e);
                return;
            }
        };
        view.stale = None;
        let rows: Vec<Row> = fresh
            .resources
            .iter()
            .map(|r| {
                let uid = format!(
                    "{}/{}/{}/{}",
                    r.group,
                    r.kind,
                    r.namespace.as_deref().unwrap_or(""),
                    r.name
                );
                let cells = vec![
                    r.kind.clone(),
                    r.namespace.clone().unwrap_or_else(|| "-".into()),
                    r.name.clone(),
                    r.sync.clone(),
                    r.health.clone(),
                    r.message.clone(),
                ];
                Row::new(uid, r.namespace.clone(), r.name.clone(), cells)
            })
            .collect();
        // Keep the cursor's row across reads.
        let selected = view.table.selected().map(|r| r.uid.clone());
        view.table.clear();
        view.table.apply(rows, &[]);
        if let Some(uid) = selected {
            view.table.select(&uid);
        }
        if let Source::AppResources { resources, .. } = &mut view.source {
            *resources = fresh;
        }
    }

    /// The selected resource, its kind, and why it can't be opened.
    pub(crate) fn selected_resource(&self) -> Result<(AppResource, KindInfo), String> {
        let Some(View::Table(view)) = self.stack.last() else { return Err(String::new()) };
        let Source::AppResources { resources, .. } = &view.source else {
            return Err(String::new());
        };
        let Some(row) = view.table.selected() else { return Err(String::new()) };
        let r = resources
            .resources
            .iter()
            .find(|r| {
                r.name == row.name
                    && r.namespace == row.namespace
                    && row.cells.first() == Some(&r.kind)
            })
            .cloned()
            .ok_or_else(String::new)?;
        let path = match &r.namespace {
            Some(ns) => format!("{} {ns}/{}", r.kind, r.name),
            None => format!("{} {}", r.kind, r.name),
        };
        if let Some(cluster) = &resources.remote {
            return Err(format!("{path} is in cluster {cluster}: not opened here"));
        }
        if r.health == "Missing" {
            return Err(format!("{path} doesn't exist yet"));
        }
        let kind = self
            .registry
            .kinds()
            .iter()
            .find(|k| k.kind == r.kind && k.group == r.group)
            .cloned()
            .ok_or_else(|| format!("this cluster doesn't serve {}", r.kind))?;
        Ok((r, kind))
    }

    /// `enter` on a resource: a child app's resources, else the object's own
    /// table, filtered to it.
    pub(crate) fn open_app_resource(&mut self) -> Vec<Effect> {
        let (r, kind) = match self.selected_resource() {
            Ok(found) => found,
            Err(why) => {
                if !why.is_empty() {
                    self.flash_warn(why);
                }
                return vec![];
            }
        };
        if kind.group == "argoproj.io" && kind.plural == "applications" {
            let app = ObjectRef { kind: kind.qualified(), namespace: r.namespace, name: r.name };
            return self.open_app_resources(app);
        }
        let ns = r.namespace.unwrap_or_else(|| "all".into());
        let name: String = r
            .name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' { c.to_string() } else { format!("\\{c}") })
            .collect();
        self.command(&format!("{} {ns} /^{name}$", kind.qualified()))
    }

    /// `d`, `y`, `X`, `l` and `r` on an app's resources.
    pub(crate) fn app_resource_key(&mut self, key: char) -> Vec<Effect> {
        if key == 'r' {
            return self.refresh_app_resources().into_iter().collect();
        }
        let on_resources = matches!(
            self.stack.last(),
            Some(View::Table(TableView { source: Source::AppResources { .. }, .. }))
        );
        if !on_resources {
            self.flash_warn(":diff works on an Argo CD app's resources (enter on an app)".into());
            return vec![];
        }
        let (r, kind) = match self.selected_resource() {
            Ok(found) => found,
            Err(why) => {
                if !why.is_empty() {
                    self.flash_warn(why);
                }
                return vec![];
            }
        };
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: if kind.namespaced { r.namespace.clone() } else { None },
            name: r.name.clone(),
        };
        match key {
            'D' => {
                let Some(View::Table(view)) = self.stack.last() else { return vec![] };
                let Source::AppResources { app, .. } = &view.source else { return vec![] };
                let app = app.clone();
                let id = self.next_id();
                let mut text = crate::TextView::empty(id, TextKind::Drift);
                text.object = Some(object.clone());
                text.app = Some(app.clone());
                self.stack.push(View::Text(text));
                vec![Effect::Drift { id, app, object }]
            }
            'd' => self.push_text(TextKind::Describe, object),
            'y' => self.push_text(TextKind::Yaml, object),
            'X' => self.push_text(TextKind::Explain, object),
            'l' if kind.plural == "pods" && kind.group.is_empty() => {
                self.ask_containers_of(r.namespace.unwrap_or_default(), r.name, ContainerUse::Logs)
            }
            'l' if crate::selects_pods(&kind) => {
                let (kind, namespace, name) = (kind.qualified(), r.namespace, r.name);
                self.ask_workload_logs(ObjectRef { kind, namespace, name })
            }
            'l' => {
                self.flash_warn("it has no logs: enter opens its table".into());
                vec![]
            }
            _ => vec![],
        }
    }
}

impl App {
    /// Asks before an Argo operation on the selected app or Rollout.
    pub(crate) fn ask_argo(&mut self, op: model::feed::ArgoOp) -> Vec<Effect> {
        use model::feed::ArgoOp;
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let kind = match &view.source {
            Source::AppResources { .. } => "rollouts.argoproj.io".to_string(),
            _ => match view.kind() {
                Some(k) => k.qualified(),
                None => return vec![],
            },
        };
        let cell = |name: &str| {
            let i = view.table.columns().iter().position(|c| c == name)?;
            row.cells.get(i).cloned()
        };
        let object = ObjectRef { kind, namespace: row.namespace.clone(), name: row.name.clone() };
        // Among an app's resources: not one in another cluster, or missing.
        if matches!(view.source, Source::AppResources { .. })
            && let Err(why) = self.selected_resource()
        {
            if !why.is_empty() {
                self.flash_warn(why);
            }
            return vec![];
        }
        let where_ = match &object.namespace {
            Some(ns) => format!("{ns}/{}", object.name),
            None => object.name.clone(),
        };
        let at = match (cell("STEP"), cell("WEIGHT")) {
            (Some(step), Some(weight)) if step != "-" => format!(" past step {step} ({weight})"),
            _ => String::new(),
        };
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is changed", self.info.context));
            return vec![];
        }
        let (title, lines) = match op {
            ArgoOp::Refresh => (
                "Refresh",
                vec![
                    format!("Refresh app {where_}?"),
                    "Argo CD compares it with git again.".into(),
                ],
            ),
            ArgoOp::HardRefresh => (
                "Hard refresh",
                vec![
                    format!("Hard-refresh app {where_}?"),
                    "The manifests are generated again.".into(),
                ],
            ),
            ArgoOp::Sync => {
                let sync = cell("SYNC").unwrap_or_default();
                let prune = if cell("AUTO-SYNC").is_some_and(|a| a.contains("prune")) {
                    "on"
                } else {
                    "off"
                };
                (
                    "Sync",
                    vec![format!(
                        "Sync {sync} app {where_} to each source's targetRevision? prune: {prune}"
                    )],
                )
            }
            ArgoOp::Terminate => {
                ("Terminate", vec![format!("Terminate the running sync of app {where_}?")])
            }
            ArgoOp::Promote => ("Promote", vec![format!("Promote rollout {where_}{at}?")]),
            ArgoOp::FullPromote => (
                "Full promote",
                vec![
                    format!("Fully promote rollout {where_}?"),
                    "All traffic goes to the new version; the remaining steps are skipped.".into(),
                ],
            ),
            ArgoOp::Abort => (
                "Abort",
                vec![
                    format!("Abort rollout {where_}?"),
                    "Traffic goes back to the stable version.".into(),
                ],
            ),
            ArgoOp::Retry => ("Retry", vec![format!("Retry rollout {where_}'s aborted update?")]),
        };
        let mut lines = lines;
        let typed = !matches!(op, ArgoOp::Refresh | ArgoOp::HardRefresh)
            && crate::actions::is_production(&self.info.context);
        let expect = typed.then(|| object.name.clone());
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: title.into(),
            lines,
            action: Action::Argo(object, op),
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }
}

/// A commit's first 7; a tag or chart version as is.
fn short(rev: &str) -> String {
    let hex = rev.len() >= 40 && rev.chars().all(|c| c.is_ascii_hexdigit());
    if hex { rev[..7].to_string() } else { rev.to_string() }
}

/// A repository's web pages, on GitHub or GitLab.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WebRepo {
    base: String,
    gitlab: bool,
}

impl WebRepo {
    fn compare(&self, old: &str, new: &str) -> String {
        let dash = if self.gitlab { "/-" } else { "" };
        format!("{}{dash}/compare/{old}...{new}", self.base)
    }

    fn commit(&self, sha: &str) -> String {
        let dash = if self.gitlab { "/-" } else { "" };
        format!("{}{dash}/commit/{sha}", self.base)
    }
}

/// `https://host/owner/repo` from an https, `git@host:` or `ssh://` URL,
/// without credentials; only hosts with `github` or `gitlab` in the name.
pub(crate) fn web_repo(url: &str) -> Result<WebRepo, String> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = if let Some(rest) = url.strip_prefix("git@") {
        rest.split_once(':').ok_or_else(|| format!("can't read {url}"))?
    } else {
        let rest =
            url.split_once("://").map(|(_, r)| r).ok_or_else(|| format!("can't read {url}"))?;
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        rest.split_once('/').ok_or_else(|| format!("can't read {url}"))?
    };
    let host = host.split(':').next().unwrap_or(host);
    let gitlab = host.contains("gitlab");
    if !gitlab && !host.contains("github") {
        return Err(format!("no web link for {host}"));
    }
    Ok(WebRepo { base: format!("https://{host}/{}", path.trim_start_matches('/')), gitlab })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_urls_become_web_links_without_credentials() {
        let gh = web_repo("https://user:token@github.com/example/shop.git").unwrap();
        assert_eq!(gh.compare("a", "b"), "https://github.com/example/shop/compare/a...b");
        assert_eq!(gh.commit("b"), "https://github.com/example/shop/commit/b");
        let ssh = web_repo("git@gitlab.example.com:team/shop.git").unwrap();
        assert_eq!(ssh.commit("b"), "https://gitlab.example.com/team/shop/-/commit/b");
        let ssh2 = web_repo("ssh://git@github.example.com:22/org/repo").unwrap();
        assert_eq!(ssh2.commit("x"), "https://github.example.com/org/repo/commit/x");
        assert_eq!(
            web_repo("https://bitbucket.org/a/b").unwrap_err(),
            "no web link for bitbucket.org"
        );
    }
}
