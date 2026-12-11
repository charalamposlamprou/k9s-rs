# k9s-rs vs k9s vs sofka (2026-12-11, v0.39.0)

This is the fourth head-to-head run, with the same harness, method and options as [2026-12-08](2026-12-08-k9s-rs-vs-k9s-vs-sofka.md), [2026-12-07](2026-12-07-k9s-rs-vs-k9s-vs-sofka.md) and [2026-12-06](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md). The method follows sofka's published [docs/benchmark-k9s.md](https://github.com/nklmilojevic/sofka/blob/main/docs/benchmark-k9s.md), re-implemented in [`scripts/bench-tui.py`](../../scripts/bench-tui.py); no code is shared. The raw data is in [`2026-12-11-k9s-rs-vs-k9s-vs-sofka.json`](2026-12-11-k9s-rs-vs-k9s-vs-sofka.json).

k9s-rs is v0.39.0, the installed Homebrew release (source at a5ff9bc; main at eb32a95). Since v0.21.0 it has gained:
- Argo CD and Argo Rollouts support (apps, canary steps, promote, abort and retry, drift with `D`);
- deploy history for Argo apps and workloads (`h`), and `:helm` for Helm releases and their revisions;
- more explain evidence (scheduling, probes, init containers, job output);
- a "what's new" view inside k9s-rs, a config file whose help comments stay current, and no more context badges.

The question for this run was whether any of that costs speed.

## Results

There were 1533 pods and 10 trials per tool. Each cell is the median with the p95 in brackets. Lower is better.

| Metric | k9s-rs | k9s | sofka |
|---|---:|---:|---:|
| Startup to ready (ms) | 132 (p95 153) | 797 (p95 876) | 136 (p95 165) |
| RSS after ready (MiB) | **46.1** (p95 49.1) | 157.7 (p95 166.5) | 63.6 (p95 65.1) |
| Idle CPU over 10 s (%) | 0.2 (p95 0.2) | 5.2 (p95 5.9) | 0.2 (p95 0.2) |
| Filter apply (ms) | **16** (p95 19) | 118 (p95 132) | 30 (p95 33) |
| Filter clear (ms) | **10** (p95 11) | 68 (p95 70) | 29 (p95 31) |
| Open StatefulSets (ms) | **20** (p95 23) | 395 (p95 397) | 44 (p95 52) |
| `--version` (ms, 100 runs) | 5 (p95 5) | 33 (p95 37) | 5 (p95 5) |
| `--help` (ms, 100 runs) | 5 (p95 6) | 34 (p95 40) | 5 (p95 6) |

No scenario timed out for any tool. Startup ranged from 111 to 156 ms for k9s-rs, 110 to 166 ms for sofka and 703 to 914 ms for k9s. On startup the two are now a statistical tie: k9s-rs is 4 ms ahead on the median, but sofka's fastest trial (110 ms) matches k9s-rs's (111 ms).

## Compared with the earlier runs (k9s-rs medians)

| Metric | 12-06 (v0.14.1) | 12-07 (M24) | 12-08 (v0.21.0) | 12-11 (v0.39.0) |
|---|---:|---:|---:|---:|
| Startup | 134 ms | 118 ms | 114 ms | 132 ms |
| RSS | 45.9 MiB | 45.0 MiB | 45.5 MiB | 46.1 MiB |
| Filter apply / clear | 16 / 10 ms | 16 / 9 ms | 16 / 10 ms | 16 / 10 ms |
| Open StatefulSets | 22 ms | 19 ms | 19 ms | 20 ms |

Filtering, view switching, idle CPU and memory are unchanged within noise (RSS is +0.6 MiB).

Startup is the exception: the median rose from 114 to 132 ms (+18 ms, about 16%), and the whole distribution moved (fastest trial 91 to 111 ms, slowest 140 to 156 ms). sofka and k9s stayed where they were (136 vs 135 ms, 797 vs 778 ms).

### Follow-up: what the startup shift was

A controlled run the same day (all binaries against one cluster, interleaved, 115 trials per version) found:

- **It's the code, not the build.** The Homebrew and local builds of v0.39.0 match (124 / 128 ms median), as do the GitHub asset and a local build of v0.21.0 (118 / 115 ms).
- **The real code cost is about 6 ms, from one change:** v0.39.0's "what's new" check writes the running version to `state.toml` at startup and flushes it to disk (`F_FULLFSYNC` on macOS) on the main thread, before the first pods request. Time from spawn to the first pods request is about 25 ms in v0.21, v0.30 and v0.38, and 29.9 ms in v0.39; with `state.toml` already holding `0.39.0` it drops back to 25 ms. The write itself measured 5.9 ms median, 4.9 ms of it the flush. The Argo, Rollouts and Helm discovery and the config-help work add nothing measurable.
- **The benchmark pays it on every launch** (each launch starts with an empty state directory); a real user pays it once per upgrade.
- **The rest of the +18 ms is session-to-session noise:** within the single controlled session, the same v0.21 binary's median moved between 114 and 125 ms.

The fix moves that write off the startup path (after the first requests); see the v0.39.1 release.

## Environment

- **Machine:** Apple M4, 24 GiB, macOS 26.7.3.
- **Cluster:** kind v0.29.0 running Kubernetes v1.33.1 with metrics-server v0.7.2, created with `scripts/dev-cluster.sh up`, `seed` and `load 1500`.
  - 1533 pods: 1500 Pending load pods, 23 from the system and seed workloads, and 10 StatefulSet pods.
  - 6 StatefulSets (`infra/bench-sts` with 5 replicas, `bench-sts-1` to `bench-sts-5` with 1 each). The earlier runs' StatefulSets were created by hand and not recorded, so these were recreated to the same names and count; the pod split is a best guess.
  - The `faults` namespace was not created. The seed's `shop` workloads include one crash-looping and one image-pull-failing pod, which the earlier runs' clusters may not have had.
- **Tools:**
  - k9s-rs: v0.39.0, `/opt/homebrew/bin/k9s-rs`;
  - k9s 0.51.0 and sofka 0.28.6, from Homebrew.

## Method and caveats

The method and caveats are the same as in the [2026-12-06 report](2026-12-06-k9s-rs-vs-k9s-vs-sofka.md#method). In short:
- each launch gets a 180×50 pty, a scrubbed environment and empty XDG directories;
- every tool runs read-only, across all namespaces, on the pods view;
- the order of tools alternates each round;
- the time to parse the screen is included in every timing;
- the cluster is local, so there is almost no network latency.

The k9s-rs binary was launched before the run, so macOS's first-launch check didn't land in a trial. Ten trials is a small sample, and the machine was otherwise idle; I saw no sign of a noisy run, but run-to-run drift of 10 to 20 ms in startup has shown up between sessions before, so compare within a run.
