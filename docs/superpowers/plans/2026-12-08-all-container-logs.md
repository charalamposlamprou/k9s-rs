# All-container logs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `l` on a pod with more than one container shows every container's log lines in one view. Each line is prefixed with its container name, in a stable per-container colour, and the prefixes are padded to one width.

**Why:** manual testing on 2026-12-08. k9s ("AllContainers") and sofka (`[name] line`) both show a multi-container pod's logs together, init containers included. Ours opens one container (M15's "smart choice"), so the init container's output (an `npm install`, say) never shows beside the app's.

**Design (approved 2026-12-08):**
- **Opening.** `l` on a pod with more than one container opens **all containers** when the pod has no `kubectl.kubernetes.io/default-container` annotation. With the annotation, `l` opens that container, as today.
  - "All containers" means init, sidecar and regular ones, in spec order. Ephemeral (debug) containers are left out.
  - This replaces M15's "one regular container opens directly even with sidecars" for `l`.
  - `enter` on a pod (the containers table), then `l` on a container row, still opens one container.
  - Single-container pods are unchanged: no prefix.
- **The view.** `LogView` gets a `containers: Vec<String>` mode (all), or a single container.
  - **Lines:** each line carries its container index. The line is drawn as `<name padded>  <text>`; the name is coloured from a small palette by index, and is always written, so colour is never the only cue.
  - **Title:** reads `all containers` in place of `:container`.
  - **Backlog order:** lines are merged by the API timestamp. Request `timestamps=true` internally, and strip the timestamp unless the timestamps mode is on. Lines that arrive later are appended in arrival order.
  - **Container ends:** one marker line in the existing marker style, `— install-otel exited (Completed, code 0) —`, replacing a silent end. The other containers' streams keep going. The view ends only when every stream has ended. The M22 down notice still applies per container.
- **Keys.**
  - `c` in a multi-container log view cycles all → container 1 → container 2 → … → all. It filters the shown lines and keeps the buffer, so nothing is re-fetched. `c` is not used in logs today; check `src/app/keymap.rs` `logs()`.
  - `/` matches the container name too, so `/node-app` works.
  - `p` (previous logs) stays per container, unchanged.
  - JSON (`J`), timestamps (`t`), wrap (`w`), window (`0`–`5`), warn+ (`!`) and follow all work after the prefix.
- **Streams.** `Effect::Logs` opens one stream per container, through the existing `stream_logs`, each tagged with its container index. The existing per-stream reconnect, gap-marker and down-notice logic is reused per container. The buffer cap (10k lines) is shared.

## Global Constraints

- `App::update` stays pure. Kubernetes access goes only through `trait Cluster`; tests use `FakeCluster`.
- Drawing stays cheap: the prefix is built only for visible lines, and the colour comes from the index.
- The existing single-container behaviour and its tests stay unchanged.
- Every behaviour change is unit-tested. Review changed snapshots as intended. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean before committing.

## Review Focus

- **A pod whose init container finished an hour ago, and whose app container logs constantly:** the init lines appear first, in timestamp order, then the app's lines. One `— install-otel exited (Completed, code 0) —` marker, and the app stream keeps following.
- **A pod with 5 containers and a 10k-line cap:** the cap is enforced across all of them, and the oldest lines go first whichever container they came from.
- **`c` cycling while following:** new lines from a hidden container don't scroll the view, and the "new lines" count only counts visible ones.
- **The pod is deleted while viewing:** one `pod is gone` ending, not one per container.
- **A pod with the default-container annotation:** `l` opens only that container, as before.

---

### Task 1: All-container logs

**Files:**
- Modify `src/app/mod.rs` (`logs_of_pod`, `open_logs`) and `src/app/views.rs` (`LogView`: containers, per-line container index, the `c` filter, the shared cap).
- Modify `src/app/keymap.rs` (`c`), `src/tui/mod.rs` (the executor runs one `stream_logs` per container) and `src/tui/logstream.rs` (tag events with the container index; a per-container end event).
- Modify `src/ui/logs.rs` (prefix, padding, colour) and `src/ui/theme.rs` (container palette, legible on dark and light).
- Modify the help and key grid (`c container` in the logs group).
- Tests go beside each file, plus `src/app/tests.rs` and `src/ui/tests.rs`.

- [ ] **Tests** (FakeCluster, paused time where useful):
  - **Opening:**
    - `l` on a pod with init `install-otel` and regular `node-app`, without the annotation, opens all containers. The title says `all containers`, and two streams are requested.
    - With the annotation, `l` opens one container.
    - A single-container pod gets no prefix.
  - **Backlog merge:** `install-otel` lines stamped earlier come before `node-app` lines, and the timestamps aren't shown unless `t` is on.
  - **Endings:**
    - One container ending gives one exit marker, and the other stream continues.
    - When all streams end, the view ends once.
    - When the pod is gone, there is a single ending.
  - **`c` and filtering:**
    - `c` cycles all → install-otel → node-app → all.
    - The new-line count and follow behave as in the Review Focus.
    - `/node-app` filters by container.
  - **Cap:** shared across containers, and the oldest lines are dropped first.
  - **Drawing:** a snapshot at 120×30 shows prefixes padded to one width. A style check shows two containers get different colours, on dark and on light.
  - **JSON:** `J` pretty-prints after the prefix.
- [ ] **Implement.**
- [ ] **Commit:** `Logs: all containers of a pod in one view, prefixed and coloured`.

### Task 2: Verify on kind, review, ship

- [ ] Seed: add a pod with an init container that logs a few lines and exits, plus a regular container that logs, for example `shop/initlog`, to `scripts/dev-cluster.sh seed`.
- [ ] Using the release build, check:
  - `l` on it shows both prefixes, init lines first, then the exit marker;
  - `c` cycles;
  - `l` on `duo` (2 regular containers) shows both.
- [ ] Update the README (logs section).
- [ ] Review, then open the PR with `release:minor`. Merge only on green CI, then check the release and the formula.
