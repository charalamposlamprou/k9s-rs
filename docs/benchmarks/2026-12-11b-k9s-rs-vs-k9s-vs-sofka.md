# k9s-rs vs k9s vs sofka (2026-12-11, second run, v0.39.1)

This is the second run today, after the v0.39.1 startup fix. It uses the same harness, method, options and cluster setup as [this morning's run](2026-12-11-k9s-rs-vs-k9s-vs-sofka.md) (v0.39.0), and as [2026-12-08](2026-12-08-k9s-rs-vs-k9s-vs-sofka.md), [2026-12-07](2026-12-07-k9s-rs-vs-k9s-vs-sofka.md) and [2026-12-06](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md). The method follows sofka's published [docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md), re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw data is in [`2026-12-11b-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-11b-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is v0.39.1, the installed Homebrew release. This morning's [follow-up](2026-12-11-k9s-rs-vs-k9s-vs-sofka.md#follow-up-what-the-startup-shift-was) traced about 6 ms of the v0.39.0 startup increase to writing `state.toml` (with a flush to disk) before the first pods request. v0.39.1 moves that write after the first requests. The question for this run was whether startup came back down.

## Results

There were 1533 pods and 10 trials per tool. Each cell is the median with the p95 in brackets. Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | 119 (p95 136) | 802 (p95 962) | 124 (p95 182) |
| RSS after ready (MiB) | **46.4** (p95 48.0) | 159.7 (p95 171.5) | 63.5 (p95 65.0) |
| Idle CPU over 10 s (%) | 0.2 (p95 0.2) | 5.1 (p95 5.9) | 0.2 (p95 0.3) |
| Filter apply (ms) | **15** (p95 17) | 117 (p95 127) | 29 (p95 34) |
| Filter clear (ms) | **10** (p95 11) | 67 (p95 70) | 27 (p95 29) |
| Open StatefulSets (ms) | **19** (p95 24) | 393 (p95 402) | 42 (p95 43) |
| `--version` (ms, 100 runs) | 5 (p95 5) | 33 (p95 35) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 6) | 34 (p95 38) | 5 (p95 6) |

No scenario timed out for any tool. Startup ranged from 96 to 141 ms for k9s-rs, 107 to 191 ms for sofka and 685 to 998 ms for k9s. On startup k9s-rs and sofka are a tie: k9s-rs is 5 ms ahead on the median, but the ranges overlap almost completely and sofka's p95 is the noisier one.

## Controlled startup: v0.39.0 vs v0.39.1

Right after the main run, in the same session and against the same cluster, I ran the two k9s-rs release binaries interleaved: the v0.39.0 GitHub release asset (`aarch64-apple-darwin`, run from its own empty directory) and the v0.39.1 Homebrew binary. Each launch was one trial of the harness, with the order alternating each round, 15 trials per version. Only startup is compared here.

| Startup to ready (ms) | v0.39.0 | v0.39.1 |
|---|---:|---:|
| Median | 98.8 | **91.0** |
| p95 | 113.2 | 117.9 |
| Fastest / slowest | 83.2 / 113.3 | 81.3 / 144.2 |
| Mean | 99.9 | 95.7 |

The median is 7.8 ms lower for v0.39.1, and in the 15 interleaved pairs (v0.39.0 minus v0.39.1) v0.39.1 was faster in 10, with a median difference of 9.3 ms. That is in line with the roughly 6 ms measured this morning, but 15 trials per version is a small sample. One v0.39.1 trial took 144 ms, which is why its p95 and slowest trial are worse than v0.39.0's, and individual pairs differ by up to 45 ms either way. I read this as "the fix removes a few milliseconds", not as a precise number.

## Compared with the earlier runs (k9s-rs medians)

| Metric | 12-06 (v0.14.1) | 12-07 (M24) | 12-08 (v0.21.0) | 12-11 (v0.39.0) | 12-11b (v0.39.1) |
|---|---:|---:|---:|---:|---:|
| Startup | 134 ms | 118 ms | 114 ms | 132 ms | 119 ms |
| RSS | 45.9 MiB | 45.0 MiB | 45.5 MiB | 46.1 MiB | 46.4 MiB |
| Filter apply / clear | 16 / 10 ms | 16 / 9 ms | 16 / 10 ms | 16 / 10 ms | 15 / 10 ms |
| Open StatefulSets | 22 ms | 19 ms | 19 ms | 20 ms | 19 ms |

Startup is back at 119 ms, from 132 ms this morning, which is 13 ms (about 10%) lower and 5 ms above the v0.21.0 run. But the main run alone cannot credit the fix. sofka's startup also fell from this morning's 136 ms to 124 ms in this run (k9s: 797 to 802 ms), so most of the 13 ms is a session effect on startup times generally. The relative position held: k9s-rs was 4 ms ahead of sofka this morning and is 5 ms ahead now. The controlled comparison above is the better evidence for the fix, and it points the same way as this morning's analysis (about 6 to 8 ms).

Filtering, view switching and idle CPU are unchanged within noise. RSS is 0.3 MiB above this morning's run and 0.5 MiB above 12-06, which is within run-to-run noise.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3.
- **Cluster:** kind v0.29.0 running Kubernetes v1.33.1 with metrics-server v0.7.2, created with `scripts/dev-cluster.sh up`, `seed` and `load 1500`, set up exactly as this morning.
  - 1533 pods: 1500 Pending load pods, 23 from the system and seed workloads, and 10 StatefulSet pods.
  - 6 StatefulSets, created by hand as this morning: `infra/bench-sts` with 5 replicas and `infra/bench-sts-1` to `infra/bench-sts-5` with 1 each (image `registry.k8s.io/pause:3.9`). The earlier runs' StatefulSets were not recorded, so the pod split is a best guess.
  - The `faults` namespace was not created.
- **Tools:**
  - k9s-rs: v0.39.1, `/opt/homebrew/bin/k9s-rs` (and the v0.39.0 release asset for the controlled comparison);
  - k9s 0.51.0 and sofka 0.28.6, from Homebrew.

## Method and caveats

The method and caveats are the same as in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method). In short:
- each launch gets a 180×50 pty, a scrubbed environment and empty XDG directories;
- every tool runs read-only, across all namespaces, on the pods view;
- the order of tools alternates each round;
- the time to parse the screen is included in every timing;
- the cluster is local, so there is almost no network latency.

The k9s-rs binary was launched before the run, so macOS's first-launch check didn't land in a trial. Ten trials is a small sample, and the machine was otherwise idle. Run-to-run drift of 10 to 20 ms in startup between sessions has now shown up again (this morning versus this run, for k9s-rs and sofka alike), so compare within a run. The controlled comparison used a separate harness invocation per trial, so each trial includes the harness's own start-up and other scenarios, but only the startup time is compared.

## Conclusion

k9s-rs v0.39.1 still starts, filters and switches views faster than k9s and sofka and uses the least memory, and it ties sofka on startup and idle CPU. The v0.39.0 startup regression is mostly gone: the controlled comparison shows a median of about 8 ms less than v0.39.0, with some overlap in the distributions at 15 trials each. The headline 132 to 119 ms drop between this morning's run and this one is larger than the fix alone, because sofka moved by a similar amount between the sessions.
