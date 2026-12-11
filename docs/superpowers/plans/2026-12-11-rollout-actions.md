# Argo Rollouts actions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Promote, full promote, abort and retry an Argo Rollout from the Rollouts table, its explain, and its row in an app's resources view — confirmed, guarded, re-checked.

**Architecture:** A status-subresource merge patch joins `trait Cluster`. A pure model module decides, per action, the refusal, the confirmation text and the patches from a Rollout object. The app wires keys per kind (as Applications' `r`/`R`/`s`/`t`), the executor re-reads and pins each patch like Application sync.

**Tech Stack:** Rust, ratatui, kube-rs; `trait Cluster`, FakeCluster, insta.

**Spec:** docs/superpowers/specs/2026-12-11-rollout-actions-design.md

## Global Constraints

- Keys on a Rollout: `p` promote, `ctrl-p` full promote, `a` abort, `r` retry; `s` and `ctrl-l` flash `<action> isn't available for Rollouts` (replacing `Rollout actions come later`). `p` on pods stays previous logs.
- Confirmations (dialog starts on Cancel), exact:
  - `Promote canary-demo past step 1/8 (20%)?` (no steps / past last: `Promote canary-demo?`)
  - `Promote canary-demo: switch traffic to the new version?` (blue-green)
  - `Resume canary-demo? (paused by hand)` (only `spec.paused`)
  - `Fully promote canary-demo? skips the remaining 7 steps; all traffic to the new version` / blue-green `Fully promote canary-demo? all traffic to the new version now`
  - `Abort canary-demo? traffic goes back to the stable version`
  - `Retry canary-demo? starts the update again from the first step`
- Full promote and abort need an update in progress: `currentPodHash != stableRS` (pause doesn't count).
- Refusals (Warn, nothing sent): `canary-demo isn't paused`, `canary-demo has no update to promote`, `canary-demo has no update to abort`, `canary-demo is already aborted`, `canary-demo isn't aborted`, `canary-demo is aborted; retry it first` (promote and full promote on an aborted Rollout).
- Patches: promote → `spec.paused: false` (main) if `spec.paused`, then status `{"pauseConditions": null}` if any (inconclusive analysis: `{"pauseConditions": null, "controllerPause": false, "currentStepIndex": i+1}`, confirmation + ` (skips the inconclusive analysis)`); full promote → `spec.paused: false` if `spec.paused`, then status `{"promoteFull": true}`; abort → status `{"abort": true}`; retry → status `{"abort": false}`.
- Each patch: fresh GET, re-run refusal, pin `metadata.resourceVersion`; on 409 repeat, 3 attempts in all, then `canary-demo kept changing; try again` (Warn). Never unpinned.
- Partial promote: `canary-demo resumed, but its pause step wasn't cleared: <reason>`; partial full promote: `canary-demo resumed, but its full promote wasn't requested: <reason>`.
- Success flash: `promote of canary-demo requested` / `full promote of …` / `abort of …` / `retry of …`.
- `--readonly` refuses all (incl. the CLI floor); guardrail names `promote` (covers full promote), `abort`, `retry`. Forbidden → the server's message as a Warn, no retry.
- Available: Rollouts table, a Rollout's own explain, Rollout rows of an app's resources view (other rows keep `changes are made from the object's own table`; remote apps keep `… is in cluster <dest>, not this one`). Not from an app's explain.
- `App::update` pure; `src/model` imports nothing from `app`.

## Review Focus

1. The canary moves on (or is aborted) while the dialog is open → refused on the fresh read, nothing sent.
2. Controller status churn → 409s resolved within 3 pinned attempts; never a blind write.
3. A canary paused both by hand and at a step → both cleared, partial result reported truthfully.
4. Key routing: `r` on an Application still refreshes, on a Deployment still restarts, on a Rollout retries; `p` on a pod still opens previous logs; `a` does nothing on other kinds.
5. Read-only and guardrails gate every path (table, explain, app-view row), including the retry attempts.

---

### Task 1: Status patch in the cluster layer

**Files:** Modify `src/cluster/mod.rs`, `src/cluster/kube.rs`, `src/cluster/fake.rs`, `src/cluster/disconnected.rs`; tests beside them.

**Interfaces:**
- Produces: `async fn patch_status_merge(&self, kind: &ResourceKind, ns: Option<&str>, name: &str, patch: serde_json::Value) -> Result<(), ClusterError>` on `trait Cluster` — JSON merge patch to the `status` subresource; `writable()` first; 409 → `ClusterError::Conflict` (as `patch_merge`); FakeCluster records it (`patches_status()` → `Vec<(String kind plural, Option<String> ns, String name, Value)>`), merges into the stored object's `status`, enforces a stale `metadata.resourceVersion` as 409 like `patch_merge`, and can simulate a 409.

- [ ] Step 1: failing tests — fake records and merges into status (`pauseConditions: null` removes the key); read-only refused and not recorded; stale resourceVersion → Conflict; Disconnected returns its usual error.
- [ ] Step 2: run, see RED.
- [ ] Step 3: implement (kube: `Api::patch_status` with `Patch::Merge`).
- [ ] Step 4: full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 5: commit `Argo: a status patch for Rollouts`.

### Task 2: Rollout action rules (model)

**Files:** Modify `src/model/argo.rs` (or a new `src/model/argo/actions.rs` if `argo.rs` is unwieldy); tests in `src/model/argo/tests.rs`.

**Interfaces:**
- Consumes: `rollout_summary`, existing pause detection in `src/model/explain/argo.rs`.
- Produces:
  - `pub enum RolloutAction { Promote, PromoteFull, Abort, Retry }` with `fn guardrail(&self) -> &'static str` (`promote`/`promote`/`abort`/`retry`) and `fn verb(&self) -> &'static str` (`promote`/`full promote`/`abort`/`retry`).
  - `pub fn rollout_refusal(action: RolloutAction, ro: &DynamicObject) -> Option<String>`
  - `pub fn rollout_confirm(action: RolloutAction, ro: &DynamicObject) -> String`
  - `pub enum RolloutPatch { Spec(Value), Status(Value) }` and `pub fn rollout_patches(action: RolloutAction, ro: &DynamicObject) -> Vec<RolloutPatch>` (promote order: Spec then Status).
  - "Update in progress": `status.currentPodHash` differs from `status.stableRS`, or paused.

- [ ] Step 1: failing tests for every refusal, every confirmation text above (canary step 1/8 20%, no steps, blue-green, manual pause, full promote with 7 remaining, aborted), and patches (manual+step pause → two patches in order; only step → one Status; full/abort/retry bodies).
- [ ] Step 2: RED. - [ ] Step 3: implement. - [ ] Step 4: full gate.
- [ ] Step 5: commit `Argo: what promote, full promote, abort and retry do to a Rollout`.

### Task 3: Keys, dialogs and execution

**Files:** Modify `src/app/keymap.rs`, `src/app/mod.rs`, `src/app/explain.rs`, `src/app/overlay.rs`, `src/tui/mod.rs`, `src/config.rs` (guardrail names), `src/ui/help.rs`, `src/ui/mod.rs`, README; tests in `src/app/tests.rs`, `src/tui/mod.rs`, `src/ui/tests.rs`.

**Interfaces:**
- Consumes: Task 1 `patch_status_merge`, `patch_merge`; Task 2 rules. Pattern: Application actions (`Pending::AppAction`, fetch-before-dialog, executor re-check/pin/retry, `is_refusal`).

- [ ] Step 1: failing app tests — each key on a Rollout in the table, its explain, and an app-view Rollout row opens the exact dialog; refusal from the watched row/fetched object flashes and opens nothing; read-only refuses all three places; guardrail blocks; remote app row keeps its flash; other app-view rows keep theirs; `s`/`ctrl-l` new text; `r` on Applications/Deployments and `p` on pods unchanged; `a` elsewhere does nothing.
- [ ] Step 2: failing executor tests (FakeCluster) — fresh-read refusal sends nothing (state changed while the dialog was open); 409 twice then success; 409 three times → `kept changing`; promote with both pauses sends Spec then Status, second failing → the partial message; Forbidden → Warn, no retry.
- [ ] Step 3: key grid and `?` help show the keys on Rollout views/rows only (snapshot).
- [ ] Step 4: RED, implement, full gate.
- [ ] Step 5: verify on the dev cluster (`DOCKER_CONFIG=$(mktemp -d) scripts/dev-cluster.sh up && … argo` if down; KUBECONFIG=.dev/kubeconfig): temporary app from argoproj/rollouts-demo `examples/canary`, image bumped to pause at step 1; from the app's resources view `p` → step advances; `ctrl-p` → Healthy 100%; bump again, `a` → aborted; `r` → canary again; `--readonly` refuses; also from `:rollouts` and the Rollout's explain. Screens in the report; delete the temporary app.
- [ ] Step 6: commit `Argo: promote, full promote, abort and retry a Rollout`.

---

Ship (controller): whole-branch review on the most capable model, PR `release:minor`, merge on green, check release and formula.
