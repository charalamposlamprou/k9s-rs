use serde_json::{Value, json};

use super::*;

const NOW: i64 = 1_800_000_000;
const A: &str = "75e500a45dccde4f55b79a64e222e0eda9cf155e";
const B: &str = "3b2c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c";
const C: &str = "1111111222222233333334444444555555566666";
const REPO: &str = "https://github.com/charalamposlamprou/kind-gitops-cluster.git";

fn ts(offset: i64) -> String {
    k8s_openapi::jiff::Timestamp::from_second(NOW + offset).unwrap().to_string()
}

fn app(history: Value) -> DynamicObject {
    serde_json::from_value(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "microservice-a", "namespace": "argocd"},
        "spec": {}, "status": {"history": history}}))
    .unwrap()
}

/// An entry as the user's cluster records it: `deployedAt` `ago` seconds before NOW, 13s after it started.
fn entry(id: i64, revision: &str, ago: i64) -> Value {
    json!({"deployStartedAt": ts(-ago - 13), "deployedAt": ts(-ago), "id": id,
        "initiatedBy": {"automated": true}, "revision": revision,
        "source": {"path": "applications/microservices/microservice-a", "repoURL": REPO, "targetRevision": "HEAD"}})
}

fn cells(row: &RowRef) -> Vec<&str> {
    row.cells.iter().map(String::as_str).collect()
}

fn deploy(revision: &str, repo: &str) -> Deploy {
    Deploy {
        id: 0,
        revision: revision.into(),
        extra_sources: 0,
        deployed_at: None,
        started_at: None,
        by: "automated".into(),
        source: "x @ HEAD".into(),
        repo_url: Some(repo.into()),
        chart: false,
    }
}

fn url(s: &str) -> Link {
    Link::Url(s.into())
}

#[test]
fn a_single_source_entry_is_projected_as_the_cluster_records_it() {
    let rows = history_rows(&app(json!([entry(0, A, 720)])));
    assert_eq!(rows.len(), 1);
    let at = (NOW - 720).to_string();
    assert_eq!(
        cells(&rows[0]),
        [at.as_str(), "75e500a", "automated", "13s", "applications/microservices/microservice-a @ HEAD"]
    );
    assert_eq!(rows[0].key, "0");
    assert_eq!(rows[0].time(0, false), Some(NOW - 720), "DEPLOYED is an age");
    let d = &app_history(&app(json!([entry(0, A, 720)])))[0];
    assert_eq!(
        (d.id, d.revision.as_str(), d.extra_sources, d.deployed_at, d.started_at),
        (0, A, 0, Some(NOW - 720), Some(NOW - 733))
    );
    assert_eq!((d.repo_url.as_deref(), d.chart), (Some(REPO), false));
}

#[test]
fn newest_first_by_id() {
    let a = app(json!([entry(0, C, 7200), entry(1, B, 3600), entry(2, A, 60)]));
    assert_eq!(app_history(&a).iter().map(|d| d.id).collect::<Vec<_>>(), [2, 1, 0]);
    assert_eq!(history_rows(&a).iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["2", "1", "0"]);
    // By id, not by where Argo CD put it.
    let a = app(json!([entry(5, A, 60), entry(3, B, 3600)]));
    assert_eq!(app_history(&a).iter().map(|d| d.id).collect::<Vec<_>>(), [5, 3]);
}

#[test]
fn no_history_is_no_rows() {
    assert!(history_rows(&app(json!([]))).is_empty());
    let none: DynamicObject = serde_json::from_value(json!({"apiVersion": "argoproj.io/v1alpha1",
        "kind": "Application", "metadata": {"name": "a"}, "spec": {}, "status": {}}))
    .unwrap();
    assert!(history_rows(&none).is_empty() && app_history(&none).is_empty());
}

#[test]
fn a_multi_source_entry_shows_its_first_source_then_plus_n() {
    let e = json!({"deployStartedAt": ts(-73), "deployedAt": ts(-60), "id": 4,
        "initiatedBy": {"automated": true}, "revisions": [A, "6.2.1"],
        "sources": [{"path": "values", "repoURL": REPO, "targetRevision": "main"},
                    {"chart": "redis", "repoURL": "https://charts.bitnami.com/bitnami", "targetRevision": "6.2.1"}]});
    let a = app(json!([e]));
    let at = (NOW - 60).to_string();
    assert_eq!(cells(&history_rows(&a)[0]), [at.as_str(), "75e500a +1", "automated", "13s", "values @ main +1"]);
    let d = &app_history(&a)[0];
    assert_eq!((d.revision.as_str(), d.extra_sources, d.repo_url.as_deref(), d.chart), (A, 1, Some(REPO), false));
}

#[test]
fn a_helm_chart_source_shows_the_chart_and_its_version() {
    let e = json!({"deployStartedAt": ts(-200), "deployedAt": ts(-80), "id": 1,
        "initiatedBy": {"automated": true}, "revision": "15.3.2",
        "source": {"chart": "redis", "repoURL": "https://charts.bitnami.com/bitnami", "targetRevision": "15.3.2"}});
    let a = app(json!([e]));
    let at = (NOW - 80).to_string();
    assert_eq!(cells(&history_rows(&a)[0]), [at.as_str(), "15.3.2", "automated", "2m", "redis @ 15.3.2"]);
    assert!(app_history(&a)[0].chart);
}

#[test]
fn a_manual_sync_is_by_its_user_and_an_unknown_start_took_dash() {
    let e = json!({"deployedAt": ts(-30), "id": 7, "initiatedBy": {"username": "alice"}, "revision": "v1.4.0",
        "source": {"path": "app", "repoURL": REPO, "targetRevision": "v1.4.0"}});
    let a = app(json!([e]));
    let at = (NOW - 30).to_string();
    assert_eq!(cells(&history_rows(&a)[0]), [at.as_str(), "v1.4.0", "alice", "-", "app @ v1.4.0"]);
    // Nobody said who.
    let e = json!({"id": 8, "revision": A, "source": {"path": "app", "repoURL": REPO}});
    assert_eq!(cells(&history_rows(&app(json!([e])))[0]), ["", "75e500a", "-", "-", "app"]);
}

#[test]
fn the_one_before_is_the_previous_different_revision() {
    // Newest first: two re-syncs of A on top of B, then C.
    let h = [deploy(A, REPO), deploy(A, REPO), deploy(B, REPO), deploy(C, REPO)];
    assert_eq!(previous_change(&h, 0), Some(2));
    assert_eq!(previous_change(&h, 1), Some(2));
    assert_eq!(previous_change(&h, 2), Some(3));
    assert_eq!(previous_change(&h, 3), None, "the oldest");
    assert_eq!(previous_change(&[deploy(A, REPO), deploy(A, REPO)], 0), None, "only re-syncs");
    assert_eq!(previous_change(&h, 9), None);
}

#[test]
fn links_are_built_for_each_github_and_gitlab_url_form() {
    let commit = |repo: &str| commit_link(&deploy(A, repo));
    let gh = url(&format!("https://github.com/org/repo/commit/{A}"));
    for repo in [
        "https://github.com/org/repo",
        "https://github.com/org/repo.git",
        "https://github.com/org/repo/",
        "git@github.com:org/repo.git",
        "ssh://git@github.com:22/org/repo.git",
        "ssh://git@github.com/org/repo",
        "https://user:token@github.com/org/repo.git",
        "https://oauth2@github.com/org/repo.git",
    ] {
        assert_eq!(commit(repo), gh, "{repo}");
    }
    assert_eq!(commit("git@github.acme.io:team/svc.git"), url(&format!("https://github.acme.io/team/svc/commit/{A}")));
    assert_eq!(commit("https://gitlab.com/a/b/c.git"), url(&format!("https://gitlab.com/a/b/c/-/commit/{A}")));
    assert_eq!(
        commit("ssh://git@gitlab.corp.example:2222/group/sub/proj.git"),
        url(&format!("https://gitlab.corp.example/group/sub/proj/-/commit/{A}"))
    );
    // A tag is linked as it is.
    assert_eq!(
        commit_link(&deploy("v1.4.0", REPO)),
        url("https://github.com/charalamposlamprou/kind-gitops-cluster/commit/v1.4.0")
    );
}

#[test]
fn compare_links_go_back_to_the_previous_different_revision_in_the_same_repo() {
    let h = [deploy(A, REPO), deploy(A, REPO), deploy(B, REPO), deploy(C, "https://github.com/org/old.git")];
    let base = "https://github.com/charalamposlamprou/kind-gitops-cluster";
    assert_eq!(compare_link(&h, 0), url(&format!("{base}/compare/{B}...{A}")));
    assert_eq!(compare_link(&h, 1), url(&format!("{base}/compare/{B}...{A}")));
    // The repo changed: no compare across repos, the commit link.
    assert_eq!(compare_link(&h, 2), url(&format!("{base}/commit/{B}")));
    // The oldest: its commit.
    assert_eq!(compare_link(&h, 3), url(&format!("https://github.com/org/old/commit/{C}")));
    // The same repo written another way is the same repo.
    let h = [deploy(A, "git@github.com:org/repo.git"), deploy(B, "https://github.com/org/repo")];
    assert_eq!(compare_link(&h, 0), url(&format!("https://github.com/org/repo/compare/{B}...{A}")));
    let h = [deploy(A, "https://gitlab.com/a/b/c"), deploy(B, "https://gitlab.com/a/b/c")];
    assert_eq!(compare_link(&h, 0), url(&format!("https://gitlab.com/a/b/c/-/compare/{B}...{A}")));
}

#[test]
fn no_link_for_an_unknown_host_a_chart_or_a_digest() {
    let plain = |text: &str, why: &str| Link::Plain { text: text.into(), why: why.into() };
    let d = deploy(A, "https://bitbucket.org/org/repo.git");
    assert_eq!(commit_link(&d), plain(A, "no web link for bitbucket.org"));
    assert_eq!(commit_link(&deploy(A, "git@bitbucket.org:org/repo.git")), plain(A, "no web link for bitbucket.org"));
    let h = [d.clone(), deploy(B, "https://bitbucket.org/org/repo.git")];
    assert_eq!(compare_link(&h, 0), plain(A, "no web link for bitbucket.org"));
    let chart = Deploy { chart: true, ..deploy("15.3.2", "https://charts.bitnami.com/bitnami") };
    assert_eq!(commit_link(&chart), plain("15.3.2", "no web link for a Helm chart"));
    let h = [chart.clone(), Deploy { revision: "15.3.1".into(), ..chart }];
    assert_eq!(compare_link(&h, 0), plain("15.3.2", "no web link for a Helm chart"));
    let digest = deploy("sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", REPO);
    assert_eq!(commit_link(&digest), plain(&digest.revision, "no web link for an OCI digest"));
    let none = Deploy { repo_url: None, ..deploy(A, REPO) };
    assert_eq!(commit_link(&none), plain(A, "no repo URL recorded"));
}

#[test]
fn the_last_deploy_line_names_it_and_the_revision_before() {
    assert_eq!(last_deploy_line(&app(json!([])), NOW), None);
    assert_eq!(
        last_deploy_line(&app(json!([entry(0, A, 720)])), NOW).as_deref(),
        Some("last deploy 12m ago at 75e500a")
    );
    // Stored oldest first; re-syncs of A skipped for `before`.
    let a = app(json!([entry(0, C, 90_000), entry(1, B, 10_800), entry(2, A, 3000), entry(3, A, 720)]));
    assert_eq!(last_deploy_line(&a, NOW).as_deref(), Some("last deploy 12m ago at 75e500a (before: 3b2c1d0, 3h ago)"));
    // Only re-syncs: nothing before.
    let a = app(json!([entry(0, A, 3000), entry(1, A, 720)]));
    assert_eq!(last_deploy_line(&a, NOW).as_deref(), Some("last deploy 12m ago at 75e500a"));
}

#[test]
fn only_a_full_commit_or_digest_is_shortened() {
    assert_eq!(short_revision(A), "75e500a");
    let sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    assert_eq!(short_revision(sha256), "9f86d08");
    for tag in ["20260101", "12345678", "deadbeef01", "v1.4.0", "HEAD", ""] {
        assert_eq!(short_revision(tag), tag);
    }
    let e = json!({"id": 1, "revision": "20260101", "source": {"path": "app", "repoURL": REPO}});
    assert_eq!(cells(&history_rows(&app(json!([e])))[0])[1], "20260101");
}

#[test]
fn a_row_is_named_by_its_revision_and_keyed_by_id_else_its_place() {
    let rows = history_rows(&app(json!([entry(3, A, 60)])));
    assert_eq!((rows[0].key.as_str(), rows[0].name.as_str()), ("3", "75e500a"));
    // No ids: their place in `status.history`, newest (last) first.
    let a = app(json!([{"revision": B, "source": {"path": "p"}}, {"revision": A, "source": {"path": "p"}}]));
    let rows = history_rows(&a);
    assert_eq!(
        rows.iter().map(|r| (r.key.as_str(), r.name.as_str())).collect::<Vec<_>>(),
        [("1", "75e500a"), ("0", "3b2c1d0")]
    );
}

#[test]
fn credentials_never_show_in_a_link_a_message_or_the_source() {
    let plain = |why: &str| Link::Plain { text: A.into(), why: why.into() };
    assert_eq!(
        commit_link(&deploy(A, "https://bot:to/ken@github.com/o/r")),
        url(&format!("https://github.com/o/r/commit/{A}"))
    );
    assert_eq!(
        commit_link(&deploy(A, "https://bot:s3cret@bitbucket.org/o/r.git")),
        plain("no web link for bitbucket.org")
    );
    assert_eq!(commit_link(&deploy(A, "https://bot:s3cret@")), plain("no web link for this repo URL"));
    assert_eq!(commit_link(&deploy(A, "bot:s3cret@")), plain("no web link for this repo URL"));
    // A source with no path or chart shows its repo URL, without who it logs in as.
    let e = json!({"id": 1, "revision": A, "source": {"repoURL": "https://bot:s3cret@git.example/o/r.git"}});
    assert_eq!(cells(&history_rows(&app(json!([e])))[0])[4], "https://git.example/o/r.git");
}

#[test]
fn each_row_carries_what_c_and_big_c_copy() {
    let a = app(json!([entry(0, C, 7200), entry(1, B, 3600), entry(2, B, 60)]));
    let (history, rows) = (app_history(&a), history_rows(&a));
    for (i, row) in rows.iter().enumerate() {
        let links = row.deploy_links.as_deref().expect("links");
        assert_eq!(links.compare, compare_link(&history, i), "{i}");
        assert_eq!(links.commit, commit_link(&history[i]), "{i}");
    }
    let web = REPO.strip_suffix(".git").unwrap();
    assert_eq!(rows[0].deploy_links.as_ref().unwrap().compare, url(&format!("{web}/compare/{C}...{B}")));
}

#[test]
fn the_newest_deploy_is_current_only_when_it_is_the_synced_revision() {
    let mut a = app(json!([entry(0, B, 3600), entry(1, A, 60)]));
    let current = |a: &DynamicObject| history_rows(a).iter().map(|r| r.current).collect::<Vec<_>>();
    assert_eq!(current(&a), [false, false], "no sync revision: nothing marked");
    a.data["status"]["sync"] = json!({"status": "Synced", "revision": A});
    assert_eq!(current(&a), [true, false]);
    // Synced to the older one (or anything else): no guessing.
    a.data["status"]["sync"]["revision"] = json!(B);
    assert_eq!(current(&a), [false, false]);
}
