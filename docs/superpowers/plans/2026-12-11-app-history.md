# Argo CD app history Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `h` on an Argo CD Application shows what was deployed and when (newest first, live), `c`/`C` copy compare/commit links, and an unhealthy app's explain names its last deploy.

**Architecture:** A pure model module parses `status.history` into deploys, rows and web links. A new pushed table mode re-projects from the watched Application (like the app resources view). Explain reads the same model.

**Tech Stack:** Rust, ratatui, kube-rs; FakeCluster, insta.

**Spec:** docs/superpowers/specs/2026-12-11-app-history-design.md

## Global Constraints

- Breadcrumb `applications(argocd) › microservice-a › history`; `esc` back; newest first by `id`.
- Columns DEPLOYED (live age of `deployedAt`), REVISION (40-hex → first 7; tag/branch/chart version as is; multi-source first `+N`), BY (`automated` / username / `-`), TOOK (`deployedAt − deployStartedAt`, `13s`/`2m`, `-`), SOURCE (`<path or chart> @ <targetRevision>`, multi-source first then `+N`).
- Empty history: `no deploys recorded yet`.
- `c` in the view: compare link vs the previous entry with a *different* revision and the *same* first-source `repoURL`; else the commit link. `C`: commit link. GitHub `<repo>/compare/<old>...<new>`, `<repo>/commit/<sha>`; GitLab `<repo>/-/compare/<old>...<new>`, `<repo>/-/commit/<sha>`. Copied as `c` copies today (clipboard + message).
- Hosts: host contains `github` or `gitlab`; forms `https://host/org/repo(.git)`, `git@host:org/repo(.git)`, `ssh://git@host(:port)/org/repo(.git)`; credentials stripped; GitLab subgroups kept. Else copy the plain revision, message `no web link for <host>`. Chart sources / OCI digests (`sha256:`): copy the version, no link.
- Explain line (Info, doesn't count), only when explain doesn't print "No problems found": `last deploy 12m ago at 75e500a (before: 3b2c1d0, 2h ago)`; `before` = previous different revision, omitted if none; no history → no line.
- `h` opens history only on Applications (table, app resources view, app explain); elsewhere nothing. Works with `--readonly`. No network beyond the watched Application.
- `App::update` pure; `src/model` imports nothing from `app`.

## Review Focus

1. Re-syncs of the same revision at the top: `c` and `before:` skip to the last different revision.
2. A repo URL that changed between two deploys: no cross-repo compare link (commit link instead).
3. SSH and credentialed repo URLs, GitHub Enterprise, GitLab subgroups: correct https links, no credentials.
4. A new deploy while the view is open: appears on top, cursor stays on its row.
5. Helm chart / unknown host sources: no link, truthful message.

---

### Task 1: History model, links and explain line

**Files:** Create `src/model/argo/history.rs` (declare in `src/model/argo.rs`); modify `src/model/explain/argo.rs` (+ wiring in `src/model/explain.rs`); tests `src/model/argo/history/tests.rs` (or inline `mod tests`), `src/model/explain/argo/tests.rs`, `src/explain_cli/tests.rs`.

**Interfaces (Produces):**
- `pub struct Deploy { pub id: i64, pub revision: String /* full, first source */, pub extra_sources: usize, pub deployed_at: Option<i64>, pub started_at: Option<i64>, pub by: String, pub source: String /* display */, pub repo_url: Option<String>, pub chart: bool }`
- `pub fn app_history(app: &DynamicObject) -> Vec<Deploy>` — newest first.
- `pub fn history_rows(app: &DynamicObject) -> Vec<RowRef>` — row key `id`, cells per Global Constraints (DEPLOYED as an Age cell).
- `pub fn short_revision(rev: &str) -> String` (reuse the existing one in argo.rs if it matches the rule).
- `pub fn previous_change(history: &[Deploy], i: usize) -> Option<usize>`
- `pub enum Link { Url(String), Plain { text: String, why: String } }`
- `pub fn commit_link(d: &Deploy) -> Link`, `pub fn compare_link(history: &[Deploy], i: usize) -> Link`
- `pub fn last_deploy_line(app: &DynamicObject, now: i64) -> Option<String>`

- [ ] Step 1: failing tests — projection from real-shaped JSON (single source; multi-source `+1`; chart source; manual sync `initiatedBy.username: alice`; missing `deployStartedAt` → TOOK `-`; empty → no rows; order by id desc); `previous_change` skipping same-revision entries; links for each URL form (https, `.git`, `git@`, `ssh://…:22/`, `https://user:token@github.com/…` stripped, GHE `github.acme.io`, gitlab subgroup `gitlab.com/a/b/c`), compare across different repoURL → commit link, unknown host → `Plain { why: "no web link for bitbucket.org" }`, chart → Plain version; explain line with 0/1/several entries and re-syncs; healthy app explain → no line (exact-output CLI test for a degraded app with history).
- [ ] Step 2: RED. Step 3: implement. Step 4: full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 5: commit `Argo: an app's deploy history, links, and the last deploy in explain`.

### Task 2: The history view and keys

**Files:** `src/app/views.rs` (`TableMode::AppHistory { app: ObjectRef }`), `src/app/mod.rs`, `src/app/explain.rs`, `src/app/keymap.rs`, `src/ui/help.rs`, `src/ui/mod.rs`, README; tests `src/app/tests.rs`, `src/ui/tests.rs` (snapshot).

**Interfaces:** Consumes Task 1 (`history_rows`, `app_history`, `compare_link`, `commit_link`, `Link`). Pattern: `TableMode::AppResources` (push, watch the one Application, re-project on its rows, breadcrumb, `esc`).

- [ ] Step 1: failing tests — `h` on an Application in the table, in its resources view, and in its explain pushes the history view with the breadcrumb; `h` on other kinds does nothing; rows update when the Application gets a new history entry (cursor stays); empty → `no deploys recorded yet`; `c` → `Effect::Copy` of the compare link / commit link / plain text with its message; `C` → commit link; `--readonly` doesn't block it; key grid/help show `h history` on Applications and `c`/`C` in the view (snapshot).
- [ ] Step 2: RED, implement, full gate.
- [ ] Step 3: verify with the release build: dev cluster (KUBECONFIG=.dev/kubeconfig, context kind-k9srs-dev) — sync an app twice (e.g. `out-of-sync`, then restore its scenario) so it has ≥2 entries, open `h`, copy a link; the user's cluster READ-ONLY only (`env -u KUBECONFIG`, context kind-local-k8s-cluster, `--readonly`): `h` on `microservice-a` and `root-app`. Screens in the report.
- [ ] Step 4: commit `Argo: h shows an app's deploy history`.

---

Ship (controller): whole-branch review, PR `release:minor`, merge on green, check release and formula.
