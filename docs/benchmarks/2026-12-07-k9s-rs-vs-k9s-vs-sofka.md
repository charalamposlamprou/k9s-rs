# k9s-rs vs k9s vs sofka (2026-12-07, after M24)

This is the second head-to-head run, with the same harness and method as [2026-12-06](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md). The method follows sofka's published [docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md), re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw data is in [`2026-12-07-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-07-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is the M24 branch build (0.16.0 plus M24): CPU/MEM columns, connecting while the terminal answers, LIST read-ahead, and pod rows built straight from JSON.

## Results

There were 1531 pods and 10 trials per tool. Each cell is the median with the p95 in brackets. Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | **118** (p95 148) | 805 (p95 1001) | 126 (p95 403) |
| RSS after ready (MiB) | **45.0** (p95 47.7) | 157.9 (p95 169.4) | 63.7 (p95 65.2) |
| Idle CPU over 10 s (%) | 0.2 (p95 0.2) | 5.4 (p95 5.8) | 0.2 (p95 0.3) |
| Filter apply (ms) | **16** (p95 21) | 186 (p95 191) | 27 (p95 30) |
| Filter clear (ms) | **9** (p95 10) | 67 (p95 68) | 27 (p95 28) |
| Open StatefulSets (ms) | **19** (p95 23) | 394 (p95 400) | 42 (p95 49) |
| `--version` (ms, 100 runs) | 5 (p95 5) | 33 (p95 35) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 5) | 33 (p95 35) | 5 (p95 5) |

No scenario timed out for any tool.

### What changed since 2026-12-06

- **Startup.** k9s-rs now leads sofka: 118 ms against 126 ms, with a tighter p95 (148 ms against 403 ms). On 2026-12-06 they were tied (134 ms against 131 ms).
  - To measure the M24 gain on its own, the M23 and M24 builds were timed alternately in one session, 12 trials each: **137 ms → 120 ms (−12%)**. Most of the gain comes from fetching the next page of the 500-pod LIST while the current page is processed. The rest is reading the kubeconfig while the terminal answers its colour query.
  - The remaining time is mostly the API server serving 4 pages (about 60 ms) and decoding the JSON (about 30 ms).
  - Larger pages (2000) were tried and measured slower (146 ms, +26 MiB RSS), so the page size stays at 500.
- **Row building**, from the criterion bench `cargo bench --bench table -- project`, on the same machine and in the same session:
  - 5k pods: 22.1 → **6.8 ms**;
  - 50k pods: 236 → **77 ms**.

  This is about 3× faster, because pods are now read straight from the JSON instead of being converted to a typed `Pod` and back. It matters most when relisting large clusters and when a burst of updates arrives.
- **Memory** is unchanged (45 MiB). The CPU/MEM columns add a small map of usage per table.
- **Interaction:** filtering and opening a view were already the fastest of the three, and they are unchanged within noise.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3.
- **Cluster:** kind v0.29.0 running Kubernetes v1.33.1, created with `scripts/dev-cluster.sh`, with metrics-server v0.7.2 installed.
  - 1531 pods: 1500 Pending load pods, plus the seed workloads and 10 StatefulSet pods.
  - 6 StatefulSets.
- **Tools:**
  - k9s-rs: the M24 branch, release build;
  - k9s 0.51.0 and sofka 0.28.6, from Homebrew.

## Method and caveats

The method and caveats are the same as in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method). In short:
- each launch gets a 180×50 pty, a scrubbed environment and empty XDG directories;
- every tool runs read-only, across all namespaces, on the pods view;
- the order of tools alternates each round;
- the time to parse the screen is included in every timing;
- the cluster is local, so there is almost no network latency.

The first launch of a freshly built binary can take about 700 ms on macOS while the system checks it. Runs were taken after a warm-up launch.
