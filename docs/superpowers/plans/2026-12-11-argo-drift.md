# Argo CD drift Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `D` on a resource of an Argo CD app shows which fields Argo CD applied now differ live; an OutOfSync app's explain summarises it per resource.

**Architecture:** A pure model (`src/model/drift.rs`) compares a live object with its `kubectl.kubernetes.io/last-applied-configuration` record under the spec's rules and renders text/summary. The app fetches the live object on `D` (and explain does bounded fetches) and shows a document view.

**Tech Stack:** Rust, ratatui, kube-rs; FakeCluster, insta.

**Spec:** docs/superpowers/specs/2026-12-11-argo-drift-design.md (decisions 1–13 are binding)

## Global Constraints

- View title `drift: <Kind> <ns>/<name>`; blocks `<path>` / `-  <applied>      (what Argo CD applied)` / `+  <live>        (live now)`; removed → `+ (removed)`; footer after a comparison (drift or no drift) `Only fields Argo CD set are compared; fields added by hand aren't shown.`; none → `No drift in the fields Argo CD set.` (+ ` git may have changed since the last sync (h shows the history).` when Argo reports the resource OutOfSync).
- Header line: `Last applied by Argo CD at <time>.` or `Last applied by <manager> at <time>, not by Argo CD: the comparison is against that.` (from `managedFields` owning the annotation).
- Messages: missing live → `<Kind>/<name> doesn't exist live: Argo CD will create it.`; no tracking → `Not in git: Argo CD would prune it.`; no annotation + `argocd-controller` Apply → `Argo CD applies this with server-side apply; there's no record to compare.`; else `No record of what was applied (server-side apply, Replace, or an object too large for the annotation); nothing to compare.`; unappliable ignore rules → `Some of this app's ignore rules can't be applied here; Argo CD may not count all of this as drift.`
- Rules: subset walk of applied keys; applied `null`/`{}`/`[]` = absent live; `ignoreDifferences` jsonPointers with kind/group/name/namespace scoping; quantities only under `resources.{limits,requests}`, `capacity`, `hard`, `storage`; int-or-string only for `port`/`targetPort`/`containerPort`; list keys: unique `name`, ports by `port`/`containerPort`+`protocol`, else positional; multi-line strings as a line diff; single-line values > 200 chars cut with `…`; paths `a.b[name=x].c[0]`.
- Secrets: never any value (applied/live, `data`/`stringData`); applied `stringData` compared to live `data` by base64-encoding it.
- Explain: Info note (doesn't count) per drifted OutOfSync resource `<name>: 2 fields changed outside git (replicas, image)` (last path segment in path order, ≤3 then `+N`), or `<name>: no record of what Argo CD applied`; ≤5 resources, 2 s each, parallel; evidence = the resource so `D` opens the view.
- `D` only in an app's resources view (local rows) and on explain findings whose evidence is a managed resource; remote rows keep their flash; elsewhere nothing. Works with `--readonly`. No writes.
- `App::update` pure; `src/model` imports nothing from `app`.

## Review Focus

1. A Rollout/Deployment whose live object has many defaulted fields (imagePullPolicy, terminationMessagePath, strategy defaults) and no real change → `No drift`.
2. Containers reordered / ports with protocol / resources `500m` vs `0.5` → no false drift; an env value `"1"` → `"1.0"` IS drift.
3. A Secret changed by hand → only paths, no values anywhere (view, explain, logs, Debug).
4. An app with `ignoreDifferences` on `/spec/replicas` and an HPA-changed replicas → no drift.
5. Annotation overwritten by a manual `kubectl apply` → the "not by Argo CD" header.

---

### Task 1: Drift model

**Files:** Create `src/model/drift.rs` (+ tests, with real-shaped fixtures); modify `src/model/mod.rs`.

**Interfaces (Produces):**
- `pub enum Shown { Value(String), Hidden }`
- `pub enum DriftEntry { Changed { path: String, applied: Shown, live: Shown }, Removed { path: String, applied: Shown }, Lines { path: String, lines: Vec<(char, String)> } }`
- `pub enum DriftOutcome { Drift(Vec<DriftEntry>), NoDrift, Missing, NotInGit, NoRecordSsa, NoRecord }`
- `pub struct DriftReport { pub kind: String, pub namespace: String, pub name: String, pub applied_by: Option<(String, bool /*argo*/, Option<i64>)>, pub outcome: DriftOutcome, pub partial_ignores: bool, pub out_of_sync: bool }`
- `pub fn drift(app: &DynamicObject, resource: &ManagedRef, live: Option<&DynamicObject>) -> DriftReport` where `ManagedRef { group, kind, namespace, name, out_of_sync: bool }` (define it here if no equivalent exists in src/model/argo.rs).
- `pub fn render(report: &DriftReport, now: i64) -> Vec<String>` and `pub fn summary(report: &DriftReport) -> Option<String>`.

- [ ] Step 1: failing tests for every Global Constraints line and Review Focus 1–5.
- [ ] Step 2: RED. Step 3: implement. Step 4: full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 5: commit `Argo: drift between what Argo CD applied and the live object`.

### Task 2: `D` view and explain summary

**Files:** `src/app/mod.rs`, `src/app/views.rs`/text views, `src/app/explain.rs`, `src/app/keymap.rs`, `src/explain_gather.rs`, `src/model/explain/argo.rs`, `src/ui/help.rs`, `src/ui/mod.rs`, README; tests in `src/app/tests.rs`, `src/explain_cli/tests.rs`, `src/ui/tests.rs`.

**Interfaces:** Consumes Task 1. Pattern: managed-row GET (`Effect::FetchManaged`), text document views (YAML/describe) with `r` refresh, explain evidence and `app_extras` bounded fetches.

- [ ] Step 1: failing tests — `D` on a local managed row fetches and opens `drift: …`; `r` refetches; remote row flash; `D` elsewhere nothing; explain notes (≤5, 2 s, not counted, evidence → `D`); exact-output CLI test with a drifted Rollout; Secret values absent from view/explain; key grid/help.
- [ ] Step 2: RED, implement, full gate.
- [ ] Step 3: verify with the release build: dev cluster (`DOCKER_CONFIG=$(mktemp -d) scripts/dev-cluster.sh up && … argo`; KUBECONFIG=.dev/kubeconfig): an app without self-heal, then `kubectl set image` and `kubectl scale` on its Deployment → `D` and explain show both; a Secret it manages edited by hand → paths only; restore. The user's cluster READ-ONLY (`env -u KUBECONFIG`, context kind-local-k8s-cluster, `--readonly`): `D` on `microservice-a`'s Rollout row (self-heal → expect no drift). Screens in the report. Take the dev cluster down afterwards.
- [ ] Step 4: commit `Argo: D shows a resource's drift, and explain sums it up`.

---

Ship (controller): whole-branch review, PR `release:minor`, merge on green, check release and formula.
