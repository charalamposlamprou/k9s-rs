# M7: Trust the Screen Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The screen never lies: stale watches are flagged and recover by themselves, logs resume, a kubeconfig without a usable current context opens a picker, and the CLI opens any view directly.

**Architecture:** Watch health is reported by the feed task as an `AppEvent` and kept per table view; log resumption and version retries live in the executor (`src/tui`), with the pure decision logic in testable functions. Startup without a context runs the normal event loop against a `Disconnected` placeholder cluster with the contexts table on top; picking one goes through the existing `:ctx` switch path.

**Tech Stack:** Rust 2024, ratatui 0.30, kube 5 (`kube::runtime::watcher`, `LogParams::since_time: Option<jiff::Timestamp>`), tokio, clap 4 + `clap_complete`.

**Spec:** `docs/PLAN.md`, section "M7: Trust the screen".

## Global Constraints

- `App::update` stays pure (no I/O); everything that touches Kubernetes goes through `trait Cluster`.
- Every behaviour change has a unit test; UI changes have an insta snapshot (`INSTA_UPDATE=always` then review the `.snap`).
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean before each commit.
- Backoff for log resume: 1 s doubling to 10 s max. Version retry: every 5 s until success.
- Badge text: `⟳ reconnecting <age>` in the table title (warn style); rows drawn dimmed while reconnecting.
- Log marker line: `— reconnected —` (dim), never matched by the log filter.

## Review Focus

- A watch that errors before its first list (RBAC forbidden): stays `Reconnecting`, the empty table shows the error text, no badge flicker.
- A relist after reconnect that drops objects deleted meanwhile: the snapshot replaces rows (existing `Init` semantics), the badge clears.
- Log resume when the pod was replaced (404): the view ends with `— stream ended: … —`, no retry loop.
- Lines with identical timestamps across a resume: only lines already shown are dropped (`log_resume_keeps_same_second_new_lines`).
- `k9s-rs ctx` when the kubeconfig has zero contexts: prints the no-contexts explanation and exits 1 (no empty picker).

---

### Task 1: Watch health badge

**Files:**
- Modify: `src/feed.rs` (emit health), `src/app/mod.rs` (`AppEvent::WatchHealth`, `TableView.health`), `src/app/views.rs` (field), `src/ui/table.rs` (badge, dim rows), `src/ui/mod.rs` (header `unreachable` when every table view is reconnecting)
- Test: `src/feed.rs` tests, `src/app/tests.rs`, `src/ui/tests.rs`

**Interfaces:**
- Produces: `pub enum WatchHealth { Live, Reconnecting { since: i64, error: String } }` in `src/feed.rs`; `AppEvent::WatchHealth { view: ViewId, health: WatchHealth }` replaces `AppEvent::WatchError`; `TableView.health: WatchHealth` replaces `TableView.error`.

- [ ] Test `feed::health_flips_on_error_and_back`: after `InitDone`, an `Error("connection refused")` sends `WatchHealth::Reconnecting{error:"connection refused",..}` once (a second error doesn't resend), then `Init`/`InitDone` sends rows and `WatchHealth::Live`; an `Apply` after an error also sends `Live`.
- [ ] Test `app::reconnecting_keeps_rows_and_sets_health` and `ui::reconnecting_badge` snapshot (title contains `⟳ reconnecting 12s`), and `ui::header_unreachable_when_all_views_reconnecting`.
- [ ] Implement; run `cargo test`; commit `M7: watch health badge`.

### Task 2: Logs resume and the version retry

**Files:**
- Create: `src/tui/logstream.rs` (move `stream_logs` here; resume loop)
- Modify: `src/cluster/mod.rs` (`LogOpts.since_time: Option<String>`), `src/cluster/kube.rs` (parse into `LogParams.since_time`), `src/cluster/fake.rs` (scripted log sessions), `src/app/mod.rs` (`AppEvent::LogResumed { view }`), `src/app/views.rs` (marker line), `src/ui/logs.rs` (draw marker), `src/tui/mod.rs` (version retry loop)
- Test: `src/tui/logstream.rs`, `src/app/views.rs`

**Interfaces:**
- Produces: `pub fn line_timestamp(line: &str) -> Option<&str>`; `pub fn already_shown(line: &str, last: Option<&str>) -> bool` (true when the line's timestamp is earlier than the last shown line's, or equal and the line is identical); `pub async fn stream_logs(view, cluster: Arc<dyn Cluster>, target: LogTarget, opts: LogOpts, tx)`; `LogView::MARK: &str` sentinel and `LogView::is_mark(&str)`.

- [ ] Tests `already_shown_*` (earlier ts skipped, equal ts + same text skipped, equal ts + new text kept, no timestamp never skipped) and `stream_logs_resumes_after_end` with `FakeCluster` scripted sessions: session 1 yields 2 lines then ends, session 2 (asked with `since_time` = line 2's timestamp) yields line 2 again + line 3; the UI receives lines 1, 2, `LogResumed`, 3. A `NotFound` error ends with `LogEnded{error}` and no further session. `previous: true` never resumes. Use `tokio::time::pause`.
- [ ] Test `log_marker_is_not_filtered_out` in `views.rs`.
- [ ] Implement; executor `FetchServerVersion` retries every 5 s until `Ok`; commit `M7: resume logs, retry the version`.

### Task 3: Context picker at startup

**Files:**
- Create: `src/cluster/disconnected.rs` (`Disconnected` cluster)
- Modify: `src/cluster/kube.rs` (`pub fn load_contexts(opts: &ConnectOpts) -> Result<Contexts>`), `src/main.rs`, `src/cli.rs` (subcommand `ctx`), `src/app/mod.rs` (`App::picker`, start view)
- Test: `src/cluster/kube.rs`, `src/app/tests.rs`

**Interfaces:**
- Produces: `pub struct Contexts { pub all: Vec<ClusterInfo>, pub current: Option<String> }`; `pub enum Startup { Connect(String), Pick { reason: Option<String> } }` and `pub fn startup(contexts: &Contexts, wanted: Option<&str>, force_picker: bool) -> Result<Startup>` (pure, in `kube.rs`; zero contexts → the existing no-contexts error); `App::picker(contexts: Vec<ClusterInfo>, readonly: bool, reason: Option<String>) -> App` whose `start()` returns no effects and shows the contexts table; `Disconnected::new(contexts)` implements `Cluster` (methods return `ClusterError::Other("no context selected")`, `watch` is `stream::pending()`).
- [ ] Tests `startup_*`: current set → `Connect(current)`; `--context x` known → `Connect(x)`; unknown → `Pick{reason: Some("no context named \"x\"")}`; no current → `Pick{reason: Some(..)}`; force (subcommand) → `Pick{reason: None}`; zero contexts → `Err` containing `no contexts`. App test: `picker_start_then_switch` (enter on a context returns `Effect::SwitchContext`, `ContextSwitched` starts normally).
- [ ] Implement; commit `M7: context picker at startup`.

### Task 4: Open a view from the CLI, -A, completion

**Files:**
- Modify: `Cargo.toml` (`clap_complete = "4"`), `src/cli.rs`, `src/main.rs`, `src/app/mod.rs` (start view; pending until discovery), `README.md` (usage)
- Test: `src/cli.rs`, `src/app/tests.rs`

**Interfaces:**
- Consumes: `App::picker` and `Startup` from Task 3.
- Produces: `Args.resource: Option<String>` (positional), `Args.all_namespaces: bool` (`-A`, conflicts with `-n`), `Args.command: Option<Sub>` with `Sub::Ctx` and `Sub::Completion { shell: clap_complete::Shell }`; `pub struct StartView { pub resource: Option<String>, pub all_namespaces: bool }` and `App.start_view` used by `start()` and by the first `ContextSwitched` after a picker start.
- [ ] Tests: `parses_resource_and_all_namespaces`, `all_namespaces_conflicts_with_namespace`, `completion_subcommand`; app `start_opens_the_requested_view`, `unknown_start_resource_waits_for_discovery` (opens when a fresh `Discovered` contains it; flashes an error and opens pods when it doesn't).
- [ ] Implement; `k9s-rs completion zsh | head -3` prints `#compdef k9s-rs`; commit `M7: open a view from the CLI, -A, completion`.

### Task 5: Verify on kind, document, ship

- [ ] `scripts/dev-cluster.sh up && seed`; drive with `tui_drive.py`: pods table, `docker stop k9srs-dev-control-plane` → wait `reconnecting`; `docker start …` → wait for the badge to clear; same with a log view open (wait `— reconnected —`, check no duplicated line numbers); kubeconfig copy without `current-context` → picker → enter → pods; `k9s-rs deploy -A`.
- [ ] README usage/keys, PLAN.md M7 notes; verification-before-completion; code review; PR with pasted output; merge; check release + formula; mark done.
