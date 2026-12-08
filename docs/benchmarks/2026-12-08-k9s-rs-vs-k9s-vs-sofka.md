# k9s-rs vs k9s vs sofka (2026-12-08, v0.21.0)

This is the third head-to-head run, with the same harness, method and cluster shape as [2026-12-07](2026-12-07-k9s-rs-vs-k9s-vs-sofka.md) and [2026-12-06](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md). The method follows sofka's published [docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md), re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw data is in [`2026-12-08-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-08-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is v0.21.0 (main at fec5270). It includes everything shipped on 2026-12-08:
- namespace and context completion in the `:` prompt, with the namespace list fetched on connect;
- all-container logs;
- severity colours in logs;
- the explain changes: recent restarts, crash loops, claims, and the failed run's last output.

The question for this run was whether any of that costs speed.

## Results

There were 1532 pods and 10 trials per tool. Each cell is the median with the p95 in brackets. Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | **114** (p95 137) | 778 (p95 828) | 135 (p95 163) |
| RSS after ready (MiB) | **45.5** (p95 48.1) | 159.2 (p95 170.7) | 64.3 (p95 66.4) |
| Idle CPU over 10 s (%) | 0.2 (p95 0.2) | 6.0 (p95 6.9) | 0.2 (p95 0.3) |
| Filter apply (ms) | **16** (p95 20) | 113 (p95 120) | 28 (p95 29) |
| Filter clear (ms) | **10** (p95 10) | 69 (p95 70) | 29 (p95 31) |
| Open StatefulSets (ms) | **19** (p95 21) | 394 (p95 403) | 42 (p95 44) |
| `--version` (ms, 100 runs) | 5 (p95 5) | 32 (p95 34) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 5) | 33 (p95 34) | 5 (p95 6) |

No scenario timed out for any tool. Startup ranged from 91 to 140 ms for k9s-rs, 109 to 171 ms for sofka and 672 to 841 ms for k9s.

## Compared with the earlier runs (k9s-rs medians)

| Metric | 12-06 (v0.14.1) | 12-07 (M24) | 12-08 (v0.21.0) |
|---|---:|---:|---:|
| Startup | 134 ms | 118 ms | 114 ms |
| RSS | 45.9 MiB | 45.0 MiB | 45.5 MiB |
| Filter apply / clear | 16 / 10 ms | 16 / 9 ms | 16 / 10 ms |
| Open StatefulSets | 22 ms | 19 ms | 19 ms |

Today's features cost nothing measurable: every metric is within the run-to-run noise of 2026-12-07. The extra namespace list at connect runs alongside the first pod list, and it doesn't show up in startup. k9s-rs leads sofka on startup for the second day running, and keeps its lead on memory, filtering and view switching.

k9s's filter apply moved from 186 ms to 113 ms between runs with no version change, which shows how noisy its timing is on this machine. Comparisons should be read within a single run.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3.
- **Cluster:** kind v0.29.0 running Kubernetes v1.33.1 with metrics-server v0.7.2, created with `scripts/dev-cluster.sh up`, `seed` and `load 1500`.
  - 1532 pods: 1500 Pending load pods, plus the seed workloads and 10 StatefulSet pods.
  - 6 StatefulSets.
  - The `faults` namespace was removed for the run, because its crash-looping pods add churn.
- **Tools:**
  - k9s-rs: v0.21.0 release build;
  - k9s 0.51.0 and sofka 0.28.6, from Homebrew.

## Method and caveats

The method and caveats are the same as in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method). In short:
- each launch gets a 180×50 pty, a scrubbed environment and empty XDG directories;
- every tool runs read-only, across all namespaces, on the pods view;
- the order of tools alternates each round;
- the time to parse the screen is included in every timing;
- the cluster is local, so there is almost no network latency.

The k9s-rs binary was launched once before the run, so macOS's first-launch check didn't land in a trial.
