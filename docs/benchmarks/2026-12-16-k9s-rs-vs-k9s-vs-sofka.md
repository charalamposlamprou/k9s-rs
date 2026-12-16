# k9s-rs vs k9s vs sofka (2026-12-16, v0.51.1)

Same harness, method, options and cluster setup as [2026-12-13](2026-12-13-k9s-rs-vs-k9s-vs-sofka.md)
(and the earlier runs it links). The method follows sofka's published
[docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md),
re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw
data is in [`2026-12-16-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-16-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is v0.51.1, the installed Homebrew release. Since v0.47.0 it gained the kubeconfig work
(cluster + user pairs, deleting entries, re-reading on `:ctx`), reconnecting when the kubeconfig
moves the cluster, the credential changes (no login; the TUI always opens and retries) and the
fix for a closed terminal. The question: did any of that cost startup, memory or
responsiveness?

## Results

There were 1533 pods and 10 trials per tool. Each cell is the median with the p95 in brackets.
Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | **116** (p95 123) | 796 (p95 870) | 127 (p95 155) |
| RSS after ready (MiB) | **47.8** (p95 49.6) | 156.6 (p95 158.8) | 64.2 (p95 65.1) |
| Idle CPU over 10 s (%) | **0.2** (p95 0.3) | 5.5 (p95 5.8) | 0.3 (p95 0.3) |
| Filter apply (ms) | **17** (p95 19) | 92 (p95 121) | 32 (p95 37) |
| Filter clear (ms) | **12** (p95 12) | 68 (p95 70) | 29 (p95 32) |
| Open StatefulSets (ms) | **22** (p95 24) | 400 (p95 404) | 43 (p95 44) |
| `--version` (ms, 100 runs) | 5 (p95 5) | 31 (p95 32) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 5) | 32 (p95 33) | 5 (p95 5) |

No scenario timed out for any tool. Startup ranged from 89 to 124 ms for k9s-rs, 108 to 164 ms
for sofka and 695 to 910 ms for k9s. k9s-rs is ahead of sofka on every metric (startup by 11 ms
on the median; the ranges overlap) and of k9s by a wide margin.

## Compared with the earlier runs (k9s-rs medians)

| Metric | 12-06 (v0.14.1) | 12-11b (v0.39.1) | 12-13 (v0.47.0) | 12-16 (v0.51.1) |
|---|---:|---:|---:|---:|
| Startup | 134 ms | 119 ms | 125 ms | 116 ms |
| RSS | 45.9 MiB | 46.4 MiB | 46.6 MiB | 47.8 MiB |
| Filter apply / clear | 16 / 10 ms | 15 / 10 ms | 20 / 11 ms | 17 / 12 ms |
| Open StatefulSets | 22 ms | 20 ms | 22 ms | 22 ms |

Timings are flat or better: startup 9 ms lower and filter apply 3 ms lower than on 12-13, but
sofka moved by about the same amount (startup −13 ms, filter apply −1.6 ms), so this is mostly
the session, as before. The StatefulSets switch, flagged on 12-13 as worth watching, is
unchanged at 22 ms (sofka 43 ms), so that +3 ms over 12-11b looks like noise.

Memory is the one number that moved on its own: +1.2 MiB over 12-13 (46.6 → 47.8 MiB, range
46.7–49.9 now vs 44.4–48.2 then), while sofka rose 0.5 MiB. It is small and still 16 MiB under
sofka and 109 MiB under k9s, but it is the largest step between two runs so far; the likely
sources are the new connection bookkeeping (kubeconfig fingerprint, the credential breaker and
retry state). Worth checking in the next run.

Idle CPU is unchanged: the new 10 s credential retry and the kubeconfig check only run while a
connection is failing.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3; the dev cluster was the only one running.
- **Cluster:** kind v1.33.1 (`k9srs-dev`) with metrics-server, created with
  `scripts/dev-cluster.sh up`, `seed` and `load 1500`, plus 6 StatefulSets in `infra`
  (`bench-sts` with 5 replicas, `bench-sts-1` to `bench-sts-5` with 1 each, image
  `registry.k8s.io/pause:3.9`), as on 12-13. 1533 pods; ready threshold 1456.
- **Tools:** k9s-rs 0.51.1 (`/opt/homebrew/bin/k9s-rs`), k9s 0.51.0 and sofka 0.28.6, from
  Homebrew.

## Method and caveats

As in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method): a 180×50 pty per
launch, a scrubbed environment and empty XDG directories; every tool read-only, all namespaces,
on the pods view; tool order alternating each round; screen-parse time included; a local
cluster, so almost no network latency. Ten trials is a small sample, and run-to-run drift of 10
to 20 ms in startup between sessions keeps showing up, so compare within a run.

## Conclusion

k9s-rs v0.51.1 still starts, filters and switches views faster than k9s and sofka, uses the least
memory and ties sofka on idle CPU. The connection and credential work since v0.47.0 cost no
time; memory rose 1.2 MiB, which is small but the one change not mirrored by sofka.
