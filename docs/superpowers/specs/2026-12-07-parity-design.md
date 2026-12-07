# Parity and beyond: what k9s and sofka do well, done our way

Status: design. On 2026-12-07 the user asked for "the go-to tool": all batches, without stopping. This document records the findings and the decisions.

## Why

On 2026-12-07 we ran k9s 0.51.0, sofka 0.28.6 and k9s-rs 0.14.1 on the same kind cluster. We captured the same 15 screens in each at 160×45:

- pods
- all namespaces
- filter
- describe
- YAML
- logs
- explain
- help
- command prompt
- deployments
- nodes
- namespaces
- contexts
- events
- CronJobs

k9s-rs already leads on speed, as the 2026-12-06 benchmark shows; startup is a tie with sofka. It also leads on these:

- the filter applies live as you type;
- the key grid;
- describe includes the object's events.

But the comparison found bugs in k9s-rs, and places where one of the others is clearly more useful. Take ideas only: no code, config formats or visuals are copied (k9s and sofka are Apache-2.0; k9s-rs is MIT).

## Goals

- Fix the bugs the comparison found.
- Every screen is at least as informative as the better of the two other tools, without adding noise.
- Pull clearly ahead on startup, the one benchmark that is a tie.

## Non-goals and anti-goals

- No k9s-style tall header, no logo, and no per-view key menu in the header. The key grid stays.
- **Anti-goal:** information that costs speed. Every addition must keep the 2026-12-06 benchmark numbers or better them; the M24 PR reruns the benchmark.
- **Anti-goal:** colour as the only carrier of meaning (unchanged rule).

## Approaches

The user chose to do all of it. It ships in three PRs, each with its own release, so each can be judged and reverted on its own:

- **M22, fixes and quick wins.** Small changes to tables, the key grid and logs.
- **M23, richer views.** Explain, the command prompt, describe and logs.
- **M24, metrics and startup.**

The alternative was one large PR. It was dropped because a regression in one area would block everything else.

## M22: fixes and quick wins

1. **Missing times show `<none>`.** An Age-type column other than AGE whose value is absent (a CronJob that never ran: LAST SCHEDULE) shows `<none>`, not the creation time. It sorts after every real time. Today `Row::time` falls back to `created` for any empty cell.
2. **A recent restart shows.**
   - A pod's RESTARTS cell reads `7 (4s ago)` when the kubelet reports when the last run ended. The age is drawn at frame time, like AGE.
   - A pod whose last restart is under 10 minutes old is drawn in the Warn colour even while it reports Running, so a crash loop never looks healthy between crashes.
   - Older restarts show only the count and the age, in the normal colour.
3. **The key grid offers only the keys that do something on that kind.**
   - `^k kill` only on pods.
   - `J owner` only on kinds that can have an owner: not namespaces, nodes or events.
   - `E events` and `X explain` not on events.
4. **Events read newest first, without the noise.**
   - `:events` opens sorted by LAST SEEN, newest first; `E` on an object already does this.
   - The event NAME column is hidden: it is a generated id.
   - The OBJECT column comes right after LAST SEEN, TYPE and REASON, as today.
5. **The current namespace is marked.** In `:ns`, the namespace the app is scoped to has a `●` in front of its name, like the current context in `:ctx`. In all-namespaces mode nothing is marked.
6. **Logs say when the container is down.**
   - When a followed stream ends cleanly and the pod is still there but the container is waiting or terminated, the view adds one line: `— container exited (Error, code 1); waiting for restart —`, using the reason and code the kubelet reports.
   - When the stream reopens, the existing gap marker follows.
   - Today the view goes quiet with no explanation.
7. **Workloads get a STATUS column.**
   - Deployments: `Ready`, `Progressing`, `Stalled` (ProgressDeadlineExceeded), `Unavailable` (the Available condition is False), or `Scaled to 0`.
   - StatefulSets: `Ready`, `Progressing` (updated or ready below desired), or `Scaled to 0`.
   - DaemonSets: `Ready`, `Progressing` (updated or ready below desired), or `Scaled to 0`.
   - The status drives the row's health:
     - Stalled and Unavailable → Error;
     - Progressing → Warn;
     - Scaled to 0 → Done.

## M23: richer views

1. **Explain, grouped.**
   - The explain view gets a headline: `Pod/x is ImagePullBackOff (0/1 ready)`, or the kind's own summary.
   - Findings are grouped under headings, each heading shown only when it has findings:
     - Containers;
     - Scheduling / placement;
     - Owner / rollout;
     - Volumes;
     - Recent evidence: the object's warning events, newest first, with times.
   - The title shows the number of findings.
   - The cursor still moves between findings, worst first within each group, and `enter` still describes.
2. **Command prompt with a list.**
   - Typing after `:` opens a list of up to 10 matches under the prompt: kinds (with short names), aliases, commands and recent commands.
   - `↑↓` moves, `tab` completes, `enter` runs.
   - Matching is fuzzy by subsequence and ranked by prefix, then by word start, then by the rest.
   - The list stays out of the way of the table's top rows when possible.
   - The inline suggestion goes.
3. **Describe in colour.**
   - Field names are in the header colour.
   - Values that signal trouble are in the error colour: `False` in Conditions and Ready, Waiting/Terminated reasons such as CrashLoopBackOff, Error, OOMKilled and ImagePullBackOff, a non-zero exit code, and Warning event rows.
   - Healthy states (Running, True, Ready) are in the ok colour.
   - Search highlighting stays on top.
4. **JSON log lines.**
   - In the logs view, `J` toggles pretty JSON: a line that parses as a JSON object is shown as `LEVEL msg key=value …`.
   - The level is coloured, and `msg`, `message`, `level`, `lvl`, `severity`, `ts` and `time` are recognised.
   - Lines that aren't JSON are unchanged.
   - Filtering applies to the raw line.

## M24: metrics and startup

1. **CPU/MEM columns.**
   - When `metrics.k8s.io` is served, pods get CPU and MEM columns, and nodes get CPU, MEM, %CPU and %MEM.
   - Values are polled every 15 s, and only for the kind on screen.
   - When the API is absent, the columns are absent, not filled with dashes.
   - The poll stops when the view closes.
   - The `kind` dev cluster gets metrics-server in `scripts/dev-cluster.sh up` (with `--kubelet-insecure-tls`), so the feature can be verified.
2. **Startup.**
   - Profile what happens between spawn and the first full table.
   - Remove what blocks the first frame. Candidates:
     - discovery before the first list;
     - skin detection;
     - config/state reads;
     - the kube client build.
   - Target: a median startup ≥ 20% faster than the 2026-12-06 run (134 ms), with the same harness.
   - Rerun `scripts/bench-tui.py` and record the new numbers in a dated report and in PLAN §4.
3. **Large tables.** Projecting 50k pods takes 212 ms (PLAN §4). Profile it and cut the obvious costs; the likely one is building a typed `Pod` from the `DynamicObject` through `serde_json`. Record the numbers before and after.

## Left to the builder

- Exact colours within the existing theme roles.
- The exact headings and wording of explain groups, within the list above.
- The ranking details of the command list beyond the order above.
