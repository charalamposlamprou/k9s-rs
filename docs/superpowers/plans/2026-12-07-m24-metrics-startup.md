# M24: Metrics columns and startup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:**
- CPU/MEM columns from `metrics.k8s.io` for pods and nodes.
- Faster startup, by connecting while terminal detection runs.
- Faster row projection for large tables.

All three are proven with the head-to-head benchmark.

**Architecture:**
- **Metrics.** A new `Cluster` method fetches usage. The executor polls it every 15 s for the kind on screen, and the table draws the values from a usage map. Rows are not re-projected.
- **Startup.** `main.rs` starts `KubeCluster::connect` on the runtime before `background::detect()` and joins it afterwards.
- **Projection.** Pods are projected straight from `DynamicObject.data` with JSON pointer lookups, skipping the `typed::<Pod>()` round trip through `serde_json::to_value`/`from_value`.

**Tech Stack:** Rust 2024, kube 5, tokio, criterion, `scripts/bench-tui.py`.

**Spec:** `docs/superpowers/specs/2026-12-07-parity-design.md`, section "M24".

## Global Constraints

- `App::update` stays pure. Kubernetes access goes only through `trait Cluster`; tests use `FakeCluster`.
- When `metrics.k8s.io` is not served, no metrics columns appear: not empty, and not dashes. A metrics API that disappears or errors hides the columns again, with no repeated error flashes. It is logged once.
- Metrics are polled only for the table on screen, every 15 s, and the poll stops when that view closes or changes kind.
- Skin detection keeps its guarantees. No terminal reply byte may reach the key reader or the shell, and the 1 s cap stays.
- Benchmark targets:
  - Startup to ready: median ≥ 20% faster than the 2026-12-06 run (134 ms → ≤ 107 ms), with `scripts/bench-tui.py`, 10 trials, on the same machine.
  - Row projection: ≥ 30% faster on `project/5k` and `project/50k` than the same machine's base, measured on the same day. Today that base is 21.6 ms / 229.5 ms; PLAN §4's older numbers came from a faster run.
- Every behaviour change is unit-tested. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean before each commit.

## Review Focus

- **A cluster without metrics-server:** no CPU/MEM columns, no error flash, and one debug log line per context. Installing metrics-server later doesn't need a restart; the next poll after discovery is refreshed finds it.
- **A pod that has no metrics yet (just started):** its CPU/MEM cells show `-`, and sorting by CPU puts such rows last in both directions.
- **Switching context while a metrics poll is in flight:** the old context's usage never lands in the new context's table.
- **A kubeconfig whose context fails to connect** (bad server): the startup error path is unchanged. The picker still opens with the same reason, and detection still completes before any output.
- **Projection of odd pods** (no status, init containers only, no ready condition, deleted with a deletion timestamp, ephemeral containers): the same cells and health as the typed path. A table-driven test compares the two over the existing pod fixtures.

---

### Task 1: Metrics from the cluster

**Files:**
- Modify `src/cluster/mod.rs`: add `async fn usage(&self, kind: UsageKind, namespace: Option<&str>) -> Result<Vec<Usage>>`, where `UsageKind` is Pods or Nodes and `Usage { namespace, name, cpu_milli: u64, mem_bytes: u64 }`. For pods, sum the containers.
- Modify `src/cluster/kube.rs`: a dynamic GET of `metrics.k8s.io/v1beta1` `pods` (namespaced or all) and `nodes`.
- Modify `src/cluster/fake.rs`: settable usage, plus an "absent" mode.
- Modify `src/cluster/disconnected.rs`.
- Modify `scripts/dev-cluster.sh up`: install metrics-server with `--kubelet-insecure-tls`. Pin the manifest version, and wait for it to be Available.
- Tests go in `src/cluster/*` and `src/model` (quantity parsing).

- [ ] **Tests:**
  - **Quantity parsing:**
    - CPU: `250m` → 250, `1` → 1000, `1500000n` → 2, `2500u` → 3. Fractional milli values round up.
    - Memory: `128Mi` → 134217728, `1Gi`, `1000k`, `12345` (bytes).
  - **FakeCluster:** returns the usage that was set; in absent mode it returns an error that the caller can recognise as "not served".
  - **kube.rs:** the request path is built correctly for namespaced, all-namespaces and nodes. Unit-test the path builder.
- [ ] **Implement.** Whether the API is served comes from discovery: the registry knows the `metrics.k8s.io` group. Expose `Registry::has_metrics()`.
- [ ] **Commit:** `M24: usage from metrics.k8s.io`.

### Task 2: CPU/MEM columns

**Files:**
- Modify `src/model/table.rs` and `src/model/columns.rs`:
  - add metric column kinds: `ColKind::Cpu` and `ColKind::Mem`, plus `CpuPct` and `MemPct` for nodes;
  - add a usage map on `TableModel` keyed by row namespace/name;
  - sort by the metric columns, with missing values last.
- Modify `src/ui/table.rs` to format the cells: `250m`, `1.2` cores at ≥ 1000m, `128Mi`, `1.5Gi`, and `37%`.
- Modify `src/app/mod.rs` and `src/tui/mod.rs`:
  - `Effect::PollUsage { view, kind, namespace }` every 15 s while the view is on top and the registry has metrics;
  - `AppEvent::Usage { view, generation, rows }`, dropped if the view or context generation changed.
- Node % columns need allocatable CPU and memory. Carry them in the node row: two hidden cells or fields, your choice, documented.
- Tests go in `src/model/table` tests, `src/app/tests.rs` and `src/ui/tests.rs`.

- [ ] **Tests:**
  - **Pods table with metrics:** CPU and MEM appear after RESTARTS/READY and before AGE; the snapshot at 120 columns is reviewed.
  - **Without metrics:** no columns, and the existing snapshots are unchanged.
  - **Nodes:** CPU, MEM, %CPU and %MEM.
  - A row without usage shows `-` and sorts last both ways.
  - `Usage` for a stale generation is ignored.
  - The poll effect is emitted every 15 s only for the top table, and stops on `esc` or a kind change.
  - A `usage` error that means "not served" hides the columns and doesn't flash.
- [ ] **Commit:** `M24: CPU and MEM columns when metrics are served`.

### Task 3: Startup — connect while detecting

**Files:**
- Modify `src/main.rs`, and `src/tui/mod.rs` if the connector hand-off needs it.
- Measure first: run `scripts/bench-tui.py --only k9s-rs --trials 5 --skip-commands` on the kind cluster with ~1500 pods, and read the debug log timestamps (`--log-level debug --log-file …`) to see where the 134 ms goes. Put the numbers in the report.

- [ ] **Tests:**
  - A unit test, with a fake slow connector and a fake detector, showing that the two overlap: total ≈ max, not sum. Inject them as closures.
  - The connect-error path still leads to the same startup outcome (picker with reason).
- [ ] **Implement:**
  - Spawn the connect future on the runtime before calling `background::detect()`, and join it after.
  - If profiling shows discovery or the first LIST also waits on the TUI starting, start them early too (warm the discovery cache read and the first watch's LIST). Keep `App::update` pure: the executor may hold the prefetched data and feed it in as the first event.
  - Record before/after with the harness.
- [ ] **Commit:** `M24: connect while the terminal answers; startup NN ms → MM ms`.

### Task 4: Faster pod projection

**Files:** Modify `src/model/columns.rs` (the Pod arm of `builtin_cells`) and `src/model/pod_status.rs` (summarize from `&serde_json::Value`). Also modify `src/model/container_choice.rs` if it re-parses. Run `benches/table.rs` (no changes needed).

- [ ] **Tests:**
  - **Equivalence:** for every pod fixture in the tests, plus the Review Focus odd pods, the pointer-based projection gives the same cells, health, containers and container_info as the current typed path. Keep the typed path in the test module only, as the oracle.
- [ ] **Implement.** Measure `cargo bench --bench table -- project` before and after, on the same machine and the same day. Target ≥ 30% faster. If another builtin kind dominates a profile, mention it but don't change it.
- [ ] **Commit:** `M24: project pods without the typed round trip (5k: A → B ms, 50k: C → D ms)`.

### Task 5: Verify, benchmark, ship

- [ ] On kind with metrics-server, check:
  - `:pods` and `:nodes` show CPU and MEM (capture screens);
  - the columns disappear when metrics-server is scaled to 0, then come back when it is scaled up;
  - startup is unchanged with `skin = "auto"` on a silent pty (1 s cap) and is faster with `skin = "dark"`.
- [ ] Rerun the head-to-head (`scripts/bench-tui.py --trials 10`) with ~1500 pods.
  - Write `docs/benchmarks/<date>-k9s-rs-vs-k9s-vs-sofka.md` with the new numbers, beside the old report.
  - Update PLAN §4 (the table and the head-to-head) and the M24 row.
- [ ] Update `README.md` (metrics columns).
- [ ] Run the whole-branch review, then open the PR with `release:minor`. Merge only on green CI, gating on the exit status of `gh pr checks --watch`. Check the release and the formula.
