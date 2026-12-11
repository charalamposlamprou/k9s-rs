# A Rollout's canary step in an app's resources view: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** In an Argo CD app's resources view, a Rollout row's MESSAGE starts with its live progress (`canary step 1/3 · 50% · CanaryPauseStep`), and the Rollout explain headline names the strategy.

**Architecture:** A pure model function turns a `RolloutSummary` into a progress text and overlays it on the managed rows (like `with_children` does for child-app health). The app's resources view gets a secondary watch on `rollouts.argoproj.io` in the namespaces of its Rollout rows (like the nodes table's `count_pods` secondary watch), whose updates re-apply the overlay.

**Tech Stack:** Rust, ratatui, kube-rs; existing `trait Cluster`, `FakeCluster`, insta.

**Spec:** docs/superpowers/specs/2026-12-11-rollout-step-in-app-view-design.md

## Global Constraints

- Canary text: `canary step <i>/<n> · <w>% · <Argo's message>`; blue-green: `blueGreen · <Argo's message>`; no Argo message: the progress alone. Separator ` · ` (as used elsewhere in the UI).
- Explain headline: `Rollout/<n> is <phase> (canary, step <i>/<n>, weight <w>%)`; blue-green `Rollout/<n> is <phase> (blueGreen)`.
- Until the Rollout has been read, or if it can't be, the row shows Argo's message as today. No error flash for a forbidden/failed watch.
- No extra watch when: the app has no Rollout rows, `Registry::has_rollouts()` is false, the app is on another cluster (`remote_cluster`), or after the view is popped.
- Watch only namespaces that hold the app's Rollout rows; a Rollout appearing in a new namespace starts a watch there.
- No new columns; ranking (problems first) and the cursor unchanged by the overlay.
- `App::update` stays pure; tests use FakeCluster; `src/model` imports nothing from `app`.

## Review Focus

1. A namespace with other Rollouts not managed by this app: only the app's rows (by namespace + name) are filled.
2. A Rollout removed from the app (or its namespace no longer holding Rollout rows): its watch for that namespace stops.
3. A canary past its last step (`3/3`, weight 100) and a canary with no weight known: text stays truthful (`canary step 3/3 · 100%`, `canary step 1/3`).
4. App of apps: the child-app health overlay and the Rollout overlay both apply on the same view without undoing each other.
5. The Rollouts watch is forbidden by RBAC: rows look exactly as before, no flash, no retry storm.

---

### Task 1: Progress text, row overlay, explain headline (model)

**Files:**
- Modify: `src/model/argo.rs` (next to `with_children`), `src/model/explain/argo.rs` (`rollout_headline`)
- Test: `src/model/argo/tests.rs`, `src/model/explain/argo/tests.rs`

**Interfaces:**
- Consumes: `RolloutSummary` / `rollout_summary(&DynamicObject)` (fields `strategy: &'static str` "Canary"/"BlueGreen"/"", `step: Option<(u32,u32)>`, `weight: Option<u32>`, `phase`, `message`).
- Produces:
  - `pub fn rollout_progress(s: &RolloutSummary) -> Option<String>`
  - `pub type Rollouts = HashMap<(String, String), RolloutSummary>` keyed by (namespace, name)
  - `pub fn with_rollouts(rows: &[RowRef], rollouts: &Rollouts) -> Vec<RowRef>` — returns new rows (never mutates shared ones); only rows whose key starts `argoproj.io/Rollout/` are changed; MESSAGE (last cell) becomes `<progress> · <old>` or `<progress>` when old is empty; no re-rank needed (health unchanged).
  - `pub fn rollout_namespaces(rows: &[RowRef]) -> BTreeSet<String>` — namespaces of the Rollout rows.

- [ ] **Step 1: Failing tests** — `rollout_progress`: canary step (1,3) weight 50 → `canary step 1/3 · 50%`; weight None → `canary step 1/3`; (3,3) weight 100 → `canary step 3/3 · 100%`; BlueGreen → `blueGreen`; "" → None. `with_rollouts`: Rollout row with Argo message `CanaryPauseStep` → `canary step 1/3 · 50% · CanaryPauseStep`; empty message → progress alone; unmatched Rollout row and a Deployment row unchanged; a Rollout of the same name in another namespace doesn't match; input rows untouched. `rollout_namespaces` returns only Rollout rows' namespaces. Headline: canary `Rollout/canary-paused is Paused (canary, step 1/3, weight 50%)`, blue-green `Rollout/blue-green is Healthy (blueGreen)` (use the existing fixtures).
- [ ] **Step 2: Run, see them fail** — `cargo test argo` → compile errors / assertion failures.
- [ ] **Step 3: Implement** the three functions and the headline change; update existing headline test expectations.
- [ ] **Step 4: Full gate** — `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` clean.
- [ ] **Step 5: Commit** `Argo: a Rollout's progress text; the explain headline names the strategy`.

### Task 2: Live Rollouts watch for an app's resources view

**Files:**
- Modify: `src/app/mod.rs` (Effect/AppEvent, AppResources handling near `overlay_child_apps`/`open_app_resources`), `src/app/views.rs` (view state for the watched namespaces and latest summaries), `src/tui/mod.rs` (executor: start/stop the secondary watch), README (Argo section, one sentence)
- Test: `src/app/tests.rs`, `src/tui/mod.rs` tests

**Interfaces:**
- Consumes: Task 1's `rollout_namespaces`, `with_rollouts`, `Rollouts`, `rollout_summary`; `Registry::has_rollouts()`; `argo::remote_cluster`; the `count_pods` secondary-watch pattern (`Effect::Watch { count_pods }` → `AppEvent::PodCounts`) as the model for running and stopping with the view.
- Produces: an Effect to (re)set the namespaces watched for a view (empty set = stop) and an AppEvent carrying a view's `Rollouts` snapshot. Names are the builder's, following existing naming.

- [ ] **Step 1: Failing tests (app, pure):**
  - opening resources of an app with Rollout rows in ns `shop` emits a watch for `{shop}`; with none → no such effect; `has_rollouts()` false → none; remote app → none;
  - an AppEvent with a summary for `shop/microservice-a` makes that row's MESSAGE `canary step 1/3 · 50% · CanaryPauseStep`; a later event with step 2 updates it;
  - the app gains a Rollout in ns `pay` → watch set becomes `{pay, shop}`; loses all Rollouts → empty set (stop);
  - `esc` on the view stops the watch (empty set or Unwatch, consistent with `count_pods`);
  - app of apps view: child-app health overlay and Rollout overlay both present;
  - cursor stays on its row after the overlay.
- [ ] **Step 2: Failing executor test:** with FakeCluster serving a Rollout in `shop`, the watch emits the snapshot; a forbidden/erroring watch emits nothing and no error flash.
- [ ] **Step 3: Run, see them fail.**
- [ ] **Step 4: Implement.** Keep the raw managed rows on the view (as `t.managed` already is) and recompute: raw → `with_children` → `with_rollouts`, on Application rows, child-apps changes, and Rollout snapshots.
- [ ] **Step 5: Full gate** clean.
- [ ] **Step 6: Verify on the dev cluster** (`scripts/dev-cluster.sh up && scripts/dev-cluster.sh argo`, needs `DOCKER_CONFIG` set to an empty temp dir): create a temporary Application whose source deploys a canary Rollout (or point one at the `rollouts` namespace's canary-paused manifests), open its resources with the release build, see `canary step …`; promote/advance (e.g. `kubectl argo rollouts promote` or patch) and see the row change live; delete the temporary app. Paste the screens.
- [ ] **Step 7: Commit** `Argo: an app's resources show its Rollouts' canary step, live`.

---

Ship (controller): whole-branch review, PR with `release:minor`, merge on green, check release and formula.
