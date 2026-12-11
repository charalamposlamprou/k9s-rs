# Workload and Helm release history Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `h` shows revisions of Rollouts, Deployments, StatefulSets and DaemonSets; `:helm` lists Helm releases with their history; an unhealthy workload's explain names its last change.

**Architecture:** Two pure model modules (workload revisions; Helm release decoding) produce rows and lines. The app generalises the v0.34 history view (`h` → a history action dispatched by kind), adds `:helm`, and feeds views from watches of the owned kind (ReplicaSets / ControllerRevisions / Helm Secrets+ConfigMaps) filtered as specified. Explain does one bounded list.

**Tech Stack:** Rust, ratatui, kube-rs; new dependency `flate2` (gzip, MIT/Apache-2.0) for Helm records; existing `base64`.

**Spec:** docs/superpowers/specs/2026-12-11-workload-history-design.md

## Global Constraints

- Workload history columns: Rollout/Deployment REVISION, CREATED, IMAGES, PODS, STATE; StatefulSet/DaemonSet REVISION, CREATED, IMAGES, STATE. Newest first by revision; `●` lead on the current/stable row. IMAGES: containers only (no init), first then `+N`. PODS `ready/replicas`. STATE per spec Goal 1 and decision 8 (`stable`/`canary`/`aborted`/`old`; blue-green `active`/`preview`/`aborted`/`old`; `current`/`old`). `c` copies the row's images, one per line.
- Breadcrumb `<kind>(<ns>) › <name> › history`; `esc` back; live.
- Owned objects matched by owner reference uid in the workload's namespace; Deployment ReplicaSets without the revision annotation skipped; ControllerRevision images from `data.spec.template.spec.containers`, else `-`.
- Explain line (Info, doesn't count; only when explain doesn't print "No problems found"): `last change: revision 5 (nginx:1.27.3), 12m ago; before: revision 4 (nginx:1.27.2)`; rollback (latest object older than the previous one's) → `rolled back` instead of the age; one revision → no `before`; none → no line. One list during gather, 2 s.
- `:helm`: NAME, NAMESPACE, REVISION, STATUS, CHART (`name-version`), APP VERSION, UPDATED; latest revision per (namespace, name) by `version` label; uninstalled hidden; current namespace or `-A`; live. `enter`/`h` → release history: REVISION, UPDATED, STATUS, CHART, APP VERSION, DESCRIPTION; newest first; `●` on `deployed`.
- Helm sources: Secrets `owner=helm`; ConfigMaps `owner=helm` when allowed (Forbidden ignored silently); Secret wins on duplicates. STATUS from the label. Decode: (Secret API base64 already decoded by the client) → Helm base64 → gzip if magic `1f 8b` → JSON; keep only `chart.metadata.{name,version,appVersion}`, `info.{status,description,last_deployed}`. Undecodable → `-`. **Nothing else kept, shown or logged** (test: a record whose values contain `s3cr3t-value` never appears in any row, message, or log line).
- `:helm` refuses with the server's reason when Secrets can't be listed.
- `h` is one history action dispatched by kind (Applications as v0.34; the four workload kinds; Helm release rows). In an app's resources view: child app row → that app; workload row → that workload; else the app.
- No `helm`/`kubectl` calls; no standing watch unless a history view or `:helm` is open. `--readonly` works. `App::update` pure; `src/model` imports nothing from `app`.

## Review Focus

1. A rolled-back Deployment (ReplicaSet reused with a higher revision but older creation) → order by revision, explain says `rolled back`.
2. A Rollout mid-canary, aborted, and blue-green with preview → each row's STATE right.
3. A Helm record with secrets in values → never visible anywhere; a corrupt record → `-`, no crash, no error storm.
4. A user without ConfigMap list permission → `:helm` still works from Secrets; without Secret permission → refused with reason.
5. `h` routing: Applications unchanged; app resources view rows route as specified; other kinds nothing.

---

### Task 1: Workload revisions model and explain line

**Files:** Create `src/model/revisions.rs` (+ tests); modify `src/model/mod.rs`, `src/model/explain.rs` / its workload path, `src/explain_gather.rs` (one bounded list of owned ReplicaSets/ControllerRevisions); tests incl. `src/explain_cli/tests.rs`.

**Interfaces (Produces):**
- `pub enum WorkloadKind { Rollout, Deployment, StatefulSet, DaemonSet }` with `fn of(group: &str, plural: &str) -> Option<Self>` and `fn owned_plural(&self) -> &'static str` (`replicasets` / `controllerrevisions`).
- `pub struct Revision { pub revision: i64, pub created: Option<i64>, pub images: Vec<String>, pub pods: Option<(i64, i64)>, pub state: &'static str, pub current: bool }`
- `pub fn workload_revisions(kind: WorkloadKind, workload: &DynamicObject, owned: &[DynamicObject]) -> Vec<Revision>` (filters by owner uid; newest first)
- `pub fn revision_rows(kind: WorkloadKind, revisions: &[Revision]) -> Vec<RowRef>` and `pub fn revision_columns(kind: WorkloadKind) -> ColumnSet`
- `pub fn last_change_line(revisions: &[Revision], now: i64) -> Option<String>`

- [ ] Step 1: failing tests per Global Constraints + Review Focus 1–2 (real-shaped ReplicaSets/ControllerRevisions/Rollout status; foreign-owner objects excluded; unannotated RS skipped; unparseable CR data → `-`).
- [ ] Step 2: RED. Step 3: implement. Step 4: full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 5: commit `History: a workload's revisions, and its last change in explain`.

### Task 2: Helm release model

**Files:** Create `src/model/helm.rs` (+ tests); modify `src/model/mod.rs`, `Cargo.toml` (`flate2`).

**Interfaces (Produces):**
- `pub struct ReleaseInfo { pub chart: String, pub chart_version: String, pub app_version: String, pub status: String, pub description: String, pub updated: Option<i64> }` (only these).
- `pub fn decode_record(obj: &DynamicObject) -> Option<ReleaseInfo>` (Secret or ConfigMap; status from the label).
- `pub fn release_rows(records: &[DynamicObject]) -> Vec<RowRef>` (latest per (ns, name), uninstalled hidden, Secret wins duplicates) and `pub fn release_columns() -> ColumnSet`
- `pub fn release_history_rows(records: &[DynamicObject], ns: &str, name: &str) -> Vec<RowRef>` and `pub fn release_history_columns() -> ColumnSet`

- [ ] Step 1: failing tests — build real records in the test (JSON → gzip → base64; Secret and ConfigMap forms; non-gzipped record), Review Focus 3 (secret values absent from every row cell and from `format!("{:?}")` of the rows; corrupt → `-`), latest/uninstalled/duplicate rules, `●` on deployed.
- [ ] Step 2: RED. Step 3: implement. Step 4: full gate. Step 5: commit `History: Helm releases and their revisions`.

### Task 3: Views, keys, `:helm`, watches

**Files:** `src/app/views.rs`, `src/app/mod.rs`, `src/app/explain.rs`, `src/app/keymap.rs`, `src/tui/mod.rs` / feed (watches of owned kinds and Helm Secrets/ConfigMaps), `src/ui/help.rs`, `src/ui/mod.rs`, README; tests in `src/app/tests.rs`, `src/tui/mod.rs`, `src/ui/tests.rs`.

**Interfaces:** Consumes Tasks 1–2. Pattern: v0.34 `TableMode::AppHistory` and the Rollouts secondary-watch pattern.

- [ ] Step 1: failing tests — `h` on each workload kind in table/explain/app-resources row opens its history (crumb); live update on a new ReplicaSet; `c` copies images; `:helm` lists releases (ns and `-A`), `enter`/`h` opens history; Forbidden ConfigMaps ignored, Forbidden Secrets → refusal with reason; `h` routing (Review Focus 5); object keys inert in history views; `--readonly` fine; watches stop on `esc`/context switch; key grid/help per view (snapshots).
- [ ] Step 2: RED, implement, full gate.
- [ ] Step 3: verify with the release build: dev cluster (KUBECONFIG=.dev/kubeconfig, context kind-k9srs-dev): a Deployment with 3 image changes and one `kubectl rollout undo`; the `rollouts` scenario's Rollouts; a StatefulSet and a DaemonSet with an image change; `helm install` + `helm upgrade` + a failed upgrade of a tiny chart into a temporary namespace (values containing `s3cr3t-value`, confirm it appears nowhere, incl. the log file). The user's cluster READ-ONLY (`env -u KUBECONFIG`, context kind-local-k8s-cluster, `--readonly`): `h` on `microservice-a` (Rollout) and `:helm`. Clean up temporary objects on the dev cluster.
- [ ] Step 4: commit `History: h on workloads, and :helm`.

---

Ship (controller): whole-branch review, PR `release:minor`, merge on green, check release and formula.
