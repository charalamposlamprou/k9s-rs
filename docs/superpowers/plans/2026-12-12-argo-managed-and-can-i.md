# "Managed by Argo CD" and `:can-i` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** explain and change confirmations say when Argo CD manages an object (and will undo a change); `:can-i` shows the user's own permissions.

**Architecture:** A pure model function decides "managed by app X" from an object and candidate Applications; the app fetches the candidates on demand (explain gather, before change dialogs). `:can-i` sends SelfSubjectAccessReviews through `trait Cluster` and shows a table.

**Tech Stack:** Rust, ratatui, kube-rs; FakeCluster, insta.

**Spec:** docs/superpowers/specs/2026-12-12-argo-managed-and-can-i-design.md

## Global Constraints

- Exact texts: explain `managed by Argo CD app <X> (self-heal on): changes made here are undone within seconds` / `managed by Argo CD app <X> (self-heal off): changes here make <X> OutOfSync until the next sync`; dialog lines `Argo CD (self-heal) will undo this.` / `Argo CD will recreate it.` (delete, self-heal on) / `This makes Argo CD app <X> OutOfSync.` (self-heal off); `:can-i` one-liner `yes: you can <verb> <resource> in <ns>` / `no: you can't <verb> <resource> in <ns>` (`in all namespaces` / `cluster-wide` as fits).
- Managed only when label `app.kubernetes.io/instance` or annotation `argocd.argoproj.io/tracking-id` names X AND Application X lists the object in `status.resources`; never from the label alone; pods never; remote apps never.
- Lookup on demand: one list of Applications (all namespaces, `metadata.name=X` field selector), 1 s bound before dialogs; none when `Registry::has_applications()` is false or the object has neither tracking marker.
- Dialog lines warn only; dialogs still start on Cancel.
- `:can-i` table columns VERB, RESOURCE, ALLOWED, REASON; ≤ ~14 SelfSubjectAccessReviews in parallel, 2 s each; failures → `unknown` + error. Works with `--readonly`.
- `App::update` pure; `src/model` imports nothing from `app`.

## Review Focus

1. A Helm-installed Deployment with `app.kubernetes.io/instance: podinfo` and no Argo app → no Argo line anywhere.
2. Two Applications with the same name in different namespaces (apps-in-any-namespace) → only the one listing the object counts.
3. Argo CD not installed / RBAC forbids listing Applications → dialogs open immediately, no line, no error flash.
4. `:can-i` on a cluster-scoped type (nodes) → cluster-wide reviews, no namespace.
5. `:can-i <verb> <unknown-resource>` → a clear message, no crash.

---

### Task 1: "Managed by Argo CD" (model, explain, dialogs)

**Files:** model in `src/model/argo.rs` (or a new `src/model/argo/managed.rs`); explain gather/notes in `src/explain_gather.rs`, `src/model/explain.rs`/`explain/argo.rs`; dialogs in `src/app/mod.rs`, executor fetch in `src/tui/mod.rs`; README; tests.

**Interfaces (Produces):** `pub struct Managed { pub app: ObjectRef, pub self_heal: bool }`; `pub fn tracked_app_name(obj: &DynamicObject) -> Option<String>`; `pub fn managed_by(obj: &DynamicObject, kind: &ResourceKind, apps: &[DynamicObject]) -> Option<Managed>`; `pub fn dialog_line(m: &Managed, action: <existing action type>) -> String`.

- [ ] Step 1: failing tests for every Global Constraints text and rule, and Review Focus 1–3.
- [ ] Step 2: RED, implement, full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 3: verify read-only on the user's cluster (`env -u KUBECONFIG`, context kind-local-k8s-cluster, `--readonly`, never write): explain on `microservice-a`'s Rollout shows the line; explain on a `podinfo` object shows none. Dialog lines on the dev cluster (`scripts/dev-cluster.sh up && argo`, then down).
- [ ] Step 4: commit `Argo: explain and change dialogs say when Argo CD manages an object`.

### Task 2: `:can-i`

**Files:** `trait Cluster` + kube/fake/disconnected (`access_review(group, resource, subresource, verb, ns) -> Result<(bool, String), ClusterError>` or similar), `src/app/command.rs` (+ KEYWORDS), view in `src/app/mod.rs`/views, help, README; tests.

- [ ] Step 1: failing tests: the table for pods in a namespace (incl. exec/log/portforward/eviction rows), for deployments (scale row), rollouts (status row), nodes (cluster-wide); the one-liner yes/no/all-namespaces; unknown resource message; a failing review → `unknown`; works with --readonly.
- [ ] Step 2: RED, implement, full gate.
- [ ] Step 3: verify read-only on the user's cluster (`:can-i` on pods, `:can-i delete pods`).
- [ ] Step 4: commit `:can-i shows what you're allowed to do`.

---

Ship (controller): whole-branch review, PR with `## What's new` and `release:minor`, merge on green, check release + formula.
