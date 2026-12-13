# M19 Helm inspector Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `m`/`n`/`v`/`D` on a Helm release revision show its manifest, notes, masked values and a comparison with another revision — read-only.

**Architecture:** A model module decodes one release record on demand into a short-lived detail struct and renders masked documents and diffs; views are document views opened from the release history table.

**Tech Stack:** Rust, ratatui, kube-rs; existing `src/model/helm.rs` decoding (base64/gzip, 64 MiB cap).

**Spec:** docs/superpowers/specs/2026-12-13-helm-inspector-design.md

## Global Constraints

- Keys in the release history view: `m` manifest, `n` notes, `v` values, `D` compare (selected vs previous, or two `space`-marked); in those views `x` reveal (per view), `a` (values only) user ↔ computed, `r` re-read, `/`, `w`, `esc`.
- Mask: `••••` for every values leaf and every Secret `data`/`stringData` value in manifests and diffs, until `x`; leaving the view re-masks.
- Texts: notes empty → `(no notes)`; diff with nothing → `No differences.`; manifest diff per object `added` / `removed` / line diff; titles `manifest: <release> rev <n>`, `notes: …`, `values: … (user|computed)`, `compare: <release> rev <a> → <b>`.
- Decode on open only; detail dropped when the view closes; never logged; not in `Debug`; one get per record, 5 s.
- Read-only: no rollback/uninstall; works with `--readonly`. `src/model` imports nothing from `app`.

## Review Focus

1. A planted secret in values and in a manifest Secret never appears unless `x` in that view — not in titles, flashes, logs, `Debug`, snapshots of masked views.
2. A ConfigMap-stored release (`owner=helm` ConfigMap) works like a Secret-stored one.
3. Revision 1 `D` (no previous) → a clear message, no crash.
4. Huge manifests (thousands of lines) open quickly; the 64 MiB decode cap still applies.
5. Computed values: nested maps merge deeply, lists replace (Helm semantics), user wins.

---

### Task 1: Release detail model

**Files:** `src/model/helm.rs` (or `src/model/helm/detail.rs`); tests.

**Interfaces (Produces):** `pub struct ReleaseDetail { … }` (manifest, notes, user values, chart values; custom `Debug` that redacts); `pub fn decode_detail(record: &DynamicObject) -> Option<ReleaseDetail>`; `pub fn manifest_doc(d: &ReleaseDetail, reveal: bool) -> String`; `pub fn notes_doc(d) -> String`; `pub fn values_doc(d, computed: bool, reveal: bool) -> String`; `pub fn compare_doc(a: &ReleaseDetail, b: &ReleaseDetail, reveal: bool) -> String`.

- [ ] Step 1: failing tests for all Global Constraints texts/masking and Review Focus 1–5.
- [ ] Step 2: RED, implement, full gate (`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
- [ ] Step 3: commit `Helm: a revision's manifest, notes, values and changes (model)`.

### Task 2: Views and keys

**Files:** `src/app/mod.rs`, `src/app/views.rs`/text kinds, `src/app/keymap.rs`, `src/tui/mod.rs` (fetch the record(s) on open), `src/ui/help.rs`, `src/ui/mod.rs`, README, docs/PLAN.md (M19 row → done, note rollback/uninstall excluded); tests.

- [ ] Step 1: failing tests for each key, marking two revisions, `x`/`a`/`r`, re-masking on leave, rev-1 compare message, ConfigMap storage, readonly.
- [ ] Step 2: RED, implement, full gate.
- [ ] Step 3: verify on the dev cluster (`DOCKER_CONFIG=$(mktemp -d) scripts/dev-cluster.sh up`; KUBECONFIG=.dev/kubeconfig): `helm install` + `helm upgrade` of a small chart with a secret value (e.g. bitnami-free: a local chart in a temp dir with a Secret template) → `m`, `n`, `v`, `a`, `x`, `D`; confirm the secret value appears only after `x` and never in the k9s-rs log; clean up and take the cluster down.
- [ ] Step 4: commit `Helm: m, n, v and D on a release revision`.

---

Ship (controller): whole-branch review, PR with `## What's new` + `release:minor`, merge on green, release + formula.
