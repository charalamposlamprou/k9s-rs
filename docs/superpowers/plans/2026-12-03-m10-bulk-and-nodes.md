# M10: Bulk and Node Operations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Act on many objects at once, manage nodes, trigger a CronJob, and roll a Deployment back, all confirmed and refused in read-only mode.

**Architecture:** Marks are a key set in `TableModel`. Bulk delete/kill and the node, trigger and rollback actions are new `Effect`s whose Kubernetes calls go through new `Cluster` methods (each refusing in read-only like the existing writes). The decisions that are easy to get wrong are pure, tested functions: the drain plan, the Job built from a CronJob, the rollback target.

**Tech Stack:** Rust 2024, ratatui 0.30, kube 5 (Eviction API via `Api<Pod>::evict`), k8s-openapi 0.29, tokio.

**Spec:** `docs/PLAN.md`, section "M10: Bulk and node operations".

## Global Constraints

- `App::update` stays pure; Kubernetes only through `trait Cluster`; `FakeCluster` records changes for tests.
- Every behaviour change unit-tested; UI changes get insta snapshots.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean before each commit.
- Every action here asks for confirmation (dialog starts on Cancel) and is refused in read-only mode, both in the app (flash `read-only mode: changes are disabled`) and in `KubeCluster` (`ClusterError::ReadOnly`).
- Keys: `space` mark/unmark and move down, `ctrl-space` mark the range from the last mark to the cursor, `ctrl-\` clear marks; `ctrl-d` delete and `ctrl-k` kill act on the marks when any, else on the cursor row; nodes: `u` cordon/uncordon, `r` drain; cronjobs: `t` trigger; deployments: `ctrl-l` rollback.
- Kill = delete with grace period 0, background propagation.
- Bulk confirmations name the count and up to the first 5 objects (`…and N more`).
- Drain: cordon, then evict every pod on the node except DaemonSet-managed and static (mirror) pods; retry evictions refused with 429 (disruption budget) for up to 60 s; report `evicted N, M still blocked` and what was skipped.
- Trigger: Job named `<cronjob>-manual-<unix seconds>` (cut to 63 characters), labels from the job template, annotation `cronjob.kubernetes.io/instantiate: manual`, controller owner reference to the CronJob.
- Rollback: to the ReplicaSet with the highest revision below the current one (`deployment.kubernetes.io/revision`), replacing `spec.template` (minus the `pod-template-hash` label) with a JSON Patch; the confirmation names the target revision and its images.

## Review Focus

- Marks on rows that disappear (deleted meanwhile): skipped silently from the bulk action, and the count in the confirmation counts only rows still present.
- A bulk delete where some deletes fail (RBAC, already gone): reported as `deleted 4 of 5: <first error>`.
- Drain of a node with only DaemonSet pods: cordons, evicts nothing, says so.
- Rollback when there is no earlier revision: a flash, no dialog.
- Terminals send `ctrl-space` as NUL and `ctrl-\` as `0x1c`: both forms are recognised.

---

### Task 1: Marks, bulk delete, kill

**Files:** Modify `src/model/table.rs` (marks), `src/app/keymap.rs`, `src/app/mod.rs`, `src/app/overlay.rs` (`Pending::DeleteMany`), `src/cluster/mod.rs` + `kube.rs` + `fake.rs` + `disconnected.rs` (`delete` gains `force: bool`), `src/tui/mod.rs` (`Effect::DeleteMany`), `src/ui/table.rs` (marker gutter, `[n marked]`), `src/ui/mod.rs` (hints/help). Tests beside each.

**Interfaces:** `TableModel::toggle_mark()`, `mark_range()`, `clear_marks()`, `marked_rows() -> Vec<RowRef>` (present rows only), `marked_count() -> usize`; `Cluster::delete(&self, kind, namespace, name, force: bool)`; `Effect::DeleteMany { targets: Vec<ObjectRef>, force: bool }`; `AppEvent::Done` reused for the summary.

- [ ] Tests: marking toggles and moves down, range marks, clear; marks survive re-sorting and filtering (keyed by uid); `ctrl-d` with 3 marks → confirmation `Delete 3 pods?` listing them → `Effect::DeleteMany{force:false}`; `ctrl-k` without marks → `Kill pod shop/x? (grace period 0)` → `DeleteMany{force:true}` of one; read-only refuses both; executor summary `deleted 4 of 5: …` via FakeCluster with one failing delete; keymap maps NUL and `Char(' ')+CONTROL` to MarkRange and `Char('4')+CONTROL`/`Char('\\')+CONTROL` to ClearMarks; snapshot with a marked row and `[2 marked]`.
- [ ] Implement; commit `M10: marks, bulk delete, kill`.

### Task 2: Cordon, uncordon, drain

**Files:** Create `src/model/drain.rs`. Modify `src/cluster/*` (`cordon`, `evict`), `src/app/mod.rs`, `src/app/overlay.rs`, `src/tui/mod.rs` (drain task), `src/ui/mod.rs`. Tests.

**Interfaces:** `pub struct DrainPlan { pub evict: Vec<(String, String)>, pub daemonset: usize, pub mirror: usize, pub emptydir: usize, pub unmanaged: usize }`, `pub fn drain_plan(pods: &[Pod]) -> DrainPlan`; `Cluster::cordon(&self, node: &str, on: bool)`, `Cluster::evict(&self, namespace: &str, pod: &str) -> Result<(), ClusterError>` (a 429 is `ClusterError::Blocked`); `Effect::Cordon { node, on }`, `Effect::PlanDrain { node }` → `AppEvent::DrainPlanned { node, plan: Result<DrainPlan, String> }` → confirmation → `Effect::Drain { node, plan }`.

- [ ] Tests: `drain_plan` skips DaemonSet-owned and mirror (`kubernetes.io/config.mirror` annotation) pods, counts emptyDir and unmanaged pods, skips finished pods; `u` on a schedulable node confirms `Cordon node x?` and on a cordoned one `Uncordon node x?`; `r` on a node → `PlanDrain` → the confirmation lists the plan; executor drain with FakeCluster: cordons, evicts, retries a `Blocked` eviction then reports `evicted 2, 1 still blocked` after the (paused-time) deadline; read-only refuses.
- [ ] Implement; commit `M10: cordon, uncordon, drain`.

### Task 3: CronJob trigger and Deployment rollback

**Files:** Create `src/model/rollout.rs`. Modify `src/cluster/*` (`create`, `patch_json`), `src/app/mod.rs`, `src/app/overlay.rs`, `src/tui/mod.rs`, `src/ui/mod.rs`. Tests.

**Interfaces:** `pub fn job_from_cronjob(cronjob: &DynamicObject, now: i64) -> Result<DynamicObject, String>`; `pub fn rollback_target(deployment: &DynamicObject, replicasets: &[DynamicObject]) -> Result<RollbackTarget, String>` with `pub struct RollbackTarget { pub revision: i64, pub template: serde_json::Value, pub images: Vec<String> }`; `Cluster::create(&self, kind, obj: DynamicObject)`, `Cluster::patch_json(&self, kind, namespace, name, patch: serde_json::Value)`; `Effect::Trigger(ObjectRef)`, `Effect::PlanRollback(ObjectRef)` → `AppEvent::RollbackPlanned { target: ObjectRef, plan: Result<RollbackTarget, String> }` → confirmation → `Effect::Rollback { target, template }`.

- [ ] Tests: `job_from_cronjob` name, labels, annotation, owner reference, spec copied, name cut to 63; `rollback_target` picks the highest revision below the current, strips `pod-template-hash`, errors when none; `t` on a cronjob confirms then `Effect::Trigger`; `ctrl-l` on a deployment → `PlanRollback` → confirmation `Roll deployment shop/web back to revision 2 (nginx:1.26)?` → `Effect::Rollback`; read-only refuses both; FakeCluster records `create jobs …` and `patch deployments …`.
- [ ] Implement; commit `M10: cronjob trigger, deployment rollback`.

### Task 4: Verify on kind, document, ship

- [ ] On kind (checked with kubectl): mark 5 load pods and delete them; kill one; cordon/uncordon and drain the node then uncordon (pods go Pending: single node); trigger a CronJob (seed one) and see its Job; roll `web` back after changing its image; read-only refuses every one.
- [ ] README keys, PLAN.md M10 notes; verification; whole-branch review; PR with pasted output; merge; check release and formula; mark done.
