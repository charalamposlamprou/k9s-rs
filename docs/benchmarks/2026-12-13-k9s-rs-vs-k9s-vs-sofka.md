# k9s-rs vs k9s vs sofka (2026-12-13, v0.47.0)

Same harness, method, options and cluster setup as [2026-12-11b](2026-12-11b-k9s-rs-vs-k9s-vs-sofka.md)
(and the earlier runs it links). The method follows sofka's published
[docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md),
re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw
data is in [`2026-12-13-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-13-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is v0.47.0, the installed Homebrew release. Since v0.39.1 it gained Xray, the Helm
inspector, Argo CD drift, Pulses and the PVC browser. The question for this run: did any of that
cost startup, memory or responsiveness?

## Results

There were 1533 pods and 10 trials per tool. Each cell is the median with the p95 in brackets.
Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | **125** (p95 138) | 827 (p95 962) | 141 (p95 173) |
| RSS after ready (MiB) | **46.6** (p95 48.2) | 164.8 (p95 170.9) | 63.7 (p95 64.8) |
| Idle CPU over 10 s (%) | **0.2** (p95 0.3) | 5.9 (p95 6.3) | 0.3 (p95 0.4) |
| Filter apply (ms) | **20** (p95 22) | 116 (p95 130) | 34 (p95 38) |
| Filter clear (ms) | **11** (p95 13) | 67 (p95 71) | 29 (p95 31) |
| Open StatefulSets (ms) | **22** (p95 25) | 402 (p95 405) | 42 (p95 44) |
| `--version` (ms, 100 runs) | 4 (p95 5) | 32 (p95 33) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 5) | 33 (p95 33) | 5 (p95 5) |

No scenario timed out for any tool. Startup ranged from 101 to 143 ms for k9s-rs, 111 to 174 ms
for sofka and 687 to 972 ms for k9s. k9s-rs is ahead of sofka on every metric in this run,
startup by 16 ms on the median (the ranges still overlap).

## Compared with the earlier runs (k9s-rs medians)

| Metric | 12-06 (v0.14.1) | 12-08 (v0.21.0) | 12-11b (v0.39.1) | 12-13 (v0.47.0) |
|---|---:|---:|---:|---:|
| Startup | 134 ms | 114 ms | 119 ms | 125 ms |
| RSS | 45.9 MiB | 45.5 MiB | 46.4 MiB | 46.6 MiB |
| Filter apply / clear | 16 / 10 ms | 16 / 10 ms | 15 / 10 ms | 20 / 11 ms |
| Open StatefulSets | 22 ms | 19 ms | 20 ms | 22 ms |

Against 12-11b, every k9s-rs number moved up a little (startup +6 ms, filter apply +5 ms,
StatefulSets +3 ms), and so did sofka's (startup +17 ms, filter apply +5.5 ms, filter clear
+2.7 ms) while k9s's stayed put or moved within its own noise. Because sofka shifted by as much or
more, I read most of this as a session effect rather than a k9s-rs regression. One difference
from 12-11b: the user's own 4-node kind cluster (with Argo CD, Loki and Prometheus) was running
in Docker on the same machine during this run, which loads the CPU the API server and the tools
share. The StatefulSets switch (+3 ms with sofka flat) is the one number not mirrored by sofka;
its ranges overlap (14.5–25.5 ms then, 18.6–25.8 ms now), so it is within noise at 10 trials, but
worth watching in the next run.

Memory is flat (+0.2 MiB over 12-11b, +0.7 MiB over 12-06) after a lot of new features, and idle
CPU is unchanged: views that aren't open cost nothing.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3. The user's kind cluster `local-k8s-cluster`
  (4 nodes) was also running in Docker.
- **Cluster:** kind v1.33.1 (`k9srs-dev`) with metrics-server, created with
  `scripts/dev-cluster.sh up`, `seed` and `load 1500`, plus 6 StatefulSets in `infra`
  (`bench-sts` with 5 replicas, `bench-sts-1` to `bench-sts-5` with 1 each, image
  `registry.k8s.io/pause:3.9`), as on 12-11. 1533 pods; ready threshold 1456.
- **Tools:** k9s-rs 0.47.0 (`/opt/homebrew/bin/k9s-rs`), k9s 0.51.0 and sofka 0.28.6, from
  Homebrew.

## Method and caveats

As in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method): a 180×50 pty per
launch, a scrubbed environment and empty XDG directories; every tool read-only, all namespaces,
on the pods view; tool order alternating each round; screen-parse time included; a local
cluster, so almost no network latency. Ten trials is a small sample, and run-to-run drift of 10
to 20 ms in startup between sessions has shown up in every comparison so far, so compare within
a run.

## Conclusion

k9s-rs v0.47.0 still starts, filters and switches views faster than k9s and sofka, uses the least
memory, and ties or beats them on idle CPU. Eight releases of features since v0.39.1 left memory
and idle CPU flat; the small upward moves in timing are matched by sofka in the same session, so
they look like machine load rather than regressions.
