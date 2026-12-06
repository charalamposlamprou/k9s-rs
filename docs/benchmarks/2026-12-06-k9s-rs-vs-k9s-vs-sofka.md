# k9s-rs vs k9s vs sofka (2026-12-06)

This is a head-to-head comparison of three Kubernetes TUIs on the same cluster, the same machine and the same terminal size. The method follows the one sofka published in [docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md). Our harness is a re-implementation, [`scripts/bench-tui.py`](../../scripts/bench-tui.py); it shares no code with sofka's. The raw data is in [`2026-12-06-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-06-k9s-rs-vs-k9s-vs-sofka.json).

## Results

There were 1529 pods and 10 trials per tool. Each cell is the median with the p95 in brackets. Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | 134 (p95 156) | 761 (p95 840) | 131 (p95 159) |
| RSS after ready (MiB) | 45.9 (p95 47.1) | 155.5 (p95 164.6) | 63.9 (p95 65.1) |
| Idle CPU over 10 s (%) | 0.2 (p95 0.2) | 5.7 (p95 6.0) | 0.2 (p95 0.3) |
| Filter apply (ms) | 16 (p95 18) | 174 (p95 183) | 23 (p95 27) |
| Filter clear (ms) | 10 (p95 10) | 64 (p95 66) | 28 (p95 29) |
| Open StatefulSets (ms) | 22 (p95 22) | 393 (p95 399) | 43 (p95 46) |
| `--version` (ms, 100 runs) | 4 (p95 5) | 32 (p95 33) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 5) | 33 (p95 36) | 5 (p95 6) |

No scenario timed out for any tool.

What the numbers say:

- **Startup is a tie between k9s-rs and sofka.** Their medians are 3 ms apart and their ranges overlap: 109–158 ms for k9s-rs and 114–172 ms for sofka. Both start about 5–6× faster than k9s, whose range was 637–879 ms.
- **Memory:** k9s-rs uses about 28% less than sofka and about 70% less than k9s.
- **Idle:** k9s-rs and sofka sit at 0.2% CPU. k9s polls at about 5.7%.
- **Interaction:**
  - Filtering is about 1.4× faster than sofka and about 11× faster than k9s.
  - Clearing a filter is about 2.8× faster than sofka.
  - Switching to StatefulSets is about 2× faster than sofka and about 18× faster than k9s.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3.
- **Cluster:** kind v0.29.0 running Kubernetes v1.33.1, created with `scripts/dev-cluster.sh`.
  - It holds 1529 pods and 6 StatefulSets (`infra/bench-sts` and `bench-sts-1` … `bench-sts-5`).
  - kubectl is v1.36.1; the harness used it only to count pods and StatefulSets.
- **Tools:**
  - k9s-rs 0.14.1, k9s 0.51.0 and sofka 0.28.6, all release builds from Homebrew.
  - Python 3.12.13, pyte and psutil drive the terminal.

## Method

- **Terminal:**
  - Every launch gets its own pty, 180×50, with `TERM=xterm-256color`.
  - The screen is parsed with pyte and polled every 5 ms.
- **Environment:**
  - The environment is scrubbed: only `PATH`, `HOME`, `KUBECONFIG`, `TERM` and the locale are kept.
  - Every `K9S_*`, `SOFKA_*` and `K9SRS_*` variable is dropped, and `K9SRS_NO_UPDATE_CHECK=1` is set.
  - `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` point at fresh, empty temp dirs for each launch, so no tool reads the user's config or state.
  - k9s honours these variables on macOS. Before running, the harness checks with `k9s info` that every k9s path is inside the temp dirs, and refuses to run otherwise.
- **Commands:** all three use the same kubeconfig, an explicit `--context`, read-only mode, all namespaces and the pods view.
  - `k9s-rs --context CTX --readonly -A pods`
  - `k9s --context CTX --readonly -A -c pods --splashless --logoless`
  - `sofka --context CTX --readonly -A pods`
- **Scenarios, run in order in each trial:**
  - **startup:** from spawn until ready. Ready means the pod total in the title is at least 1452 (95% of `kubectl get pods -A`) and at least 20 rows show a pod status.
  - **rss:** the process tree's RSS, 5 s after ready. It is the median of 5 samples taken 0.25 s apart.
  - **idle_cpu:** the process tree's CPU over 10 s with no input.
  - **filter_apply:** type `/`, then `bench-sts-1-0`, then Enter. The timer stops when the title shows 1 and the row is visible.
    - sofka filters fuzzily, so the harness picks a Running pod whose name is neither a substring nor a subsequence of any other pod's `namespace name`.
  - **filter_clear:** press Escape. The timer stops when the shown count is back above the threshold.
  - **open_statefulsets:** type `:statefulsets` and Enter. The timer stops when the StatefulSets title shows at least 5.
- **Order:** trials alternate the tool order each round (k9s-rs, k9s, sofka, then sofka, k9s, k9s-rs) to spread warm-up and caching effects evenly.
- **Command timings:** `--version` and `--help` were timed with 1 warm-up run and 100 measured runs, output to `/dev/null`. k9s uses `version --short` because it has no `--version`.

## Caveats

- **Warm discovery cache.** `HOME` is kept, so kubeconfig lookups and the API server behave as they would for a user. Each tool's own XDG cache starts empty, but the kind API server and the OS file cache are warm after the first round. The alternating order spreads that warm-up across all three tools.
- **Parsing is included in the timings.** Each interaction time covers writing the keys, the tool redrawing, and pyte parsing the output until the condition holds. pyte's cost is the same for every tool but isn't zero; the 5 ms poll sets the floor. Differences under about 5 ms are within noise.
- **A local cluster only.** kind on loopback has almost no network latency. Over a real network, startup is dominated by the API server's list latency for every tool, and the gaps would shrink.
- **One machine and one cluster shape.** The numbers come from 1529 mostly idle pods. Clusters with many more objects, or with heavy churn, may rank differently.
- **Readiness is defined by the title count.** Each tool shows its count differently (`pods(all)[N]`, `Pods(all)[N]`, `pods [N …`). The harness parses all three forms, and it also requires rows with a pod status on screen, so no tool counts as ready on its title alone.

## Reproduce

```sh
scripts/dev-cluster.sh up           # kind cluster k9srs-dev, writes .dev/kubeconfig
# add load until there are ~1500 pods and ≥5 StatefulSets, as in this run
uv run --with pyte --with psutil scripts/bench-tui.py --trials 10
```

`--check` prints each tool's screen at readiness, after filtering and on StatefulSets, then exits, so you can confirm that each condition matches what you expect. `--only k9s-rs,sofka` limits the tools. The run writes `docs/benchmarks/<date>-k9s-rs-vs-k9s-vs-sofka.json` and prints the table above.
