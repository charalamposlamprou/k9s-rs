# M18 Pulses: one screen for how the cluster is doing

Status: design (small project). The user picked M18 on 2026-12-13 and said "ok go" to the open
question about when they'd use it, so the calls below are the builder's (marked *call*); PLAN.md
§M18 is the scope.

## Why

k9s (`:pulses`) and sofka (`:pulse`) both have a cluster summary; k9s-rs doesn't. The screen
answers "is anything wrong here, and where?" in the first second, and gets you there in one key.

## Goals

1. **`:pulses`** (alias `:pulse`) opens a live summary of the current context in the current
   namespace scope (all namespaces when the scope is all); title `pulses(<scope>)`. Nodes are
   cluster-wide. Read-only: no write keys; fine with `--readonly`.
2. **A headline** on top: `All healthy` (Ok colour), or e.g. `3 failing · 2 progressing ·
   1 node not ready` (worst colour first). It counts what the tiles below count.
3. **Tiles**, one per kind, each with its total and counts by the health the tables already
   colour rows by (`Health`: ok / progressing (Warn) / failing (Error) / done), drawn in those
   colours, plus a one-line bar of the shares:
   - **Nodes:** ready, not ready, cordoned; with metrics-server, CPU and memory use of the
     cluster (sum of use / sum of allocatable) and the busiest node by each.
   - **Pods:** running, pending, failing, completed; and **restarted in the last hour** (pods
     with a container whose last termination finished within the hour).
   - **Deployments, StatefulSets, DaemonSets, Jobs, CronJobs** (CronJobs: active, suspended),
     **PVCs** (bound, pending, lost).
   - **Argo CD apps** (synced/out of sync, healthy/progressing/degraded) and **Rollouts**, only
     when their CRDs are served (as the `:apps`/`:rollouts` views decide today).
   - A kind with zero objects shows `0` (dim); a kind the user may not list shows `no access`
     (dim) and is left out of the headline; a kind still loading shows `…`.
4. **Recent warnings:** the Warning events of the last hour in scope, newest first, the same
   reason on the same object folded into one line (`BackOff ×12 pod/web-1 2m`), as many as
   fit. The count (`×N`, shown only above 1), the message and the time are all the newest
   event's of the fold (its `series.count`, else `count`, else 1), never a sum across the
   events: kubelet's three `Failed` events for an unpullable image (`Failed to pull image …`
   ×4, `Error: ErrImagePull` ×4, `Error: ImagePullBackOff` ×7, newest) read
   `Failed ×7  pod/default/mypod  Error: ImagePullBackOff`.
5. **Live:** the counts follow the watches (no polling except metrics, every 15 s as the
   tables do); a watch that drops shows the table's stale marker on the tile and resumes as
   tables do.
6. **Keys:** arrows / `hjkl` move between tiles and the warnings list; `enter` on a tile opens
   that kind's table in the same scope, with faults only (`ctrl-z`) on when the tile has any
   failing or progressing rows; `enter` on a warning opens its involved object's table
   filtered to it, in its namespace; `r` re-reads; `esc` back; `?` help. `/` is not used
   here (*call*).

```
╭ pulses(all) ─────────────────────────────────────────────────────────────╮
│ 3 failing · 2 progressing · 1 node not ready                             │
│                                                                          │
│ Nodes 4         Pods 182               Deployments 31   StatefulSets 6   │
│ ✓3 ✗1 ⊘0        ✓171 ◐4 ✗3 ●4 ↻7/1h    ✓29 ◐2           ✓6               │
│ CPU 41% MEM 63% ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇░░     ▇▇▇▇▇▇▇▇▇▇▇▇░    ▇▇▇▇▇▇▇▇         │
│ …                                                                        │
│ Warnings (last hour)                                                     │
│ BackOff ×12        pod/apps/web-7d9f-x2k   Back-off restarting failed…  2m │
│ FailedScheduling ×3 pod/apps/api-5c8-q1   0/4 nodes are available…     9m │
╰──────────────────────────────────────────────────────────────────────────╯
```
(the sketch is the builder's *call*; symbols and layout may change, colours carry the meaning).

## Non-goals

- No history or graphs over time; no per-namespace breakdown; no alerts/notifications.
- No startup option to open on pulses (can come later via config).
- No new health rules: tiles count with the same `Health` the tables use (so a tile and its
  `ctrl-z` table always agree).

## Anti-goals

- **Must not load the cluster or k9s-rs:** watches only while the view is open, stopped when
  it closes; one watch per kind in scope, reusing the table watch machinery (paging,
  read-ahead, resume); opening never blocks on a slow or refused kind. On 5k pods the screen
  draws within the frame budget of PLAN §4.
- Never shows Secret contents (Secrets aren't a tile).
- A refused list never fails the screen: that tile says `no access`.

## Approaches

- **Chosen:** a view of its own that starts its own watches per kind (the existing `Watch`
  effect and row projectors) and counts rows by `Health`. Same rules as the tables, no new
  per-kind logic beyond the tile breakdowns.
- Rejected: counting with one-off LISTs refreshed on a timer (stale between refreshes, more
  load on big clusters); summarising only tables already open (misses kinds not opened).

## Left to the builder

Tile order and wrapping by width, the exact symbols, how the warnings fold and cut, the
pods-restarted rule details, focus drawing, the `:pulses` help section and README section,
PLAN.md M18 → done, tests (FakeCluster: counts per kind and health, no-access and missing-CRD
tiles, headline wording, `enter` opening the right table with faults on, events folding,
5k-pod frame time, watches stopped on leave), a verification on the dev cluster.
