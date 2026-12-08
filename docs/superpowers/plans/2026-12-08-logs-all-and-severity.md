# Logs: all containers despite the default annotation; severity colour Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:**
1. `l` on a pod with more than one container opens all containers, even when the pod has `kubectl.kubernetes.io/default-container`.
2. Plain log lines are coloured by severity: warnings amber, errors red. This uses the same rules as `!`.

**Why:** manual testing on 2026-12-08.
- The Grafana pod (kube-prometheus-stack) has 3 containers and the annotation `default-container: grafana`, so v0.19.0 opened only `grafana`. k9s and sofka show all 3.
- sofka also colours a whole line amber or red by its level, outside any JSON mode. Ours only colours levels in `J` mode.

**Design (approved 2026-12-08):**
- **Opening.** `logs_of_pod`: more than one container → all containers, always.
  - The annotated default container, when it exists, comes **first** in the container order: first prefix, first entry in the `c` cycle, first colour. The rest stay in spec order.
  - A single-container pod is unchanged.
  - `enter`, then `l` on a container row, still opens one container.
- **Severity colour.** When `J` is off, a line that `is_error` is drawn in the error colour and a line that `is_severe` (but not an error) in the warn colour. The colour applies to the message text only; the container prefix keeps its own colour and the markers keep theirs. Search matches still draw on top. With `J` on, today's JSON level colouring stays.
- **logfmt levels.** `has_level` (`src/app/views.rs`) treats a logfmt `level=`, `lvl=` or `severity=` key as authoritative, like the JSON `level`. So `level=info msg="… error …"` is not an error. The value may be quoted, and case doesn't matter. Without such a key, the whole-word scan stays. `!` uses the same function, so the colour and the filter keep agreeing.

## Global Constraints

- Drawing stays cheap. The level is judged only for visible lines; cache it per line if a profile shows a need. The JSON parse in `has_level` already exists.
- Colour never carries meaning alone. The level word is in the text, and `!` filters on the same rule.
- Every behaviour change is unit-tested. Review changed snapshots as intended. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean before committing.

## Review Focus

- **The Grafana-like pod** (annotation `grafana`; sidecars `grafana-sc-dashboard` and `grafana-sc-datasources`): `l` opens all 3, `grafana` comes first, and `c` goes to `grafana` first.
- **`level=info msg="Database locked" error="database is locked"`:** not red, and `!` leaves it out. A JSON `"level": "WARNING"` line is amber, and `level=error` is red.
- **A line with no level that contains the word `ERROR`:** red, and `!` keeps it (unchanged).
- **Light skin:** amber and red stay readable.
- **A long wrapped line:** every wrapped row of the message carries the colour.

---

### Task 1: All containers by default, and severity colour

**Files:**
- Modify `src/app/mod.rs` (`logs_of_pod`; reorder so the default comes first) and `src/app/views.rs` (`has_level` with logfmt keys).
- Modify `src/ui/logs.rs` (the line colour) and `src/ui/theme.rs` (reuse the warn and error roles).
- Update the README logs row.
- Tests go in `src/app/tests.rs`, beside `views.rs`, and in `src/ui/tests.rs`.

- [ ] **Tests:**
  - **Opening:**
    - The annotated 3-container pod opens all containers, with the default first in `containers` and in the `c` cycle.
    - A pod without the annotation is in spec order (unchanged).
  - **`has_level`:**
    - `level=info … error=…` → not severe.
    - `level=warn` → severe, not error.
    - `level="ERROR"` → error.
    - `lvl=debug` → not severe.
    - With no key, the word scan is unchanged.
  - **Drawing:**
    - An error line's message cells use the error colour, a warn line's use the warn colour, and an info line is uncoloured.
    - The prefix keeps the container colour.
    - A search match on an error line keeps the match style.
    - The wrapped rows of an error line are all red.
    - Checked on dark and on light.
- [ ] **Implement.**
- [ ] **Commit:** `Logs: all containers despite the default annotation; colour lines by severity`.

### Task 2: Verify on kind, review, ship

- [ ] Seed: give `shop/initlog`, or a new pod, the default-container annotation, and a line at each level (logfmt and JSON).
- [ ] Using the release build:
  - `l` opens all containers, with the default first;
  - the levels are coloured;
  - `!` agrees with the colours.
- [ ] Review, then open the PR with `release:minor`. Merge only on green CI, then check the release and the formula.
