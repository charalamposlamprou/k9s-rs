# Argo Rollouts actions: promote, full promote, abort, retry

Status: design; amended during build (decisions 1, 2, 9) to mirror the plugin exactly. Requested 2026-12-11 ("add promote to k9s-rs"); scope and placement
proposed by me, placement confirmed by the user ("everywhere you see the rollout").

## Why

The user follows canaries in k9s-rs (Applications → app → resources, where a Rollout row
now shows `canary step 1/8 · 20% · CanaryPauseStep`, live). To act on a paused canary they
must leave the TUI for `kubectl argo rollouts promote`, the Rollouts dashboard, or the
Argo CD UI. They want to decide and act where they watch: go on, go all the way, or stop.

## Goals

1. Four actions on an Argo Rollout:
   - **promote** (`p`): continue past the current pause.
   - **full promote** (`ctrl-p`): skip all remaining steps; all traffic to the new version.
   - **abort** (`a`): stop the update; traffic back to stable.
   - **retry** (`r`): start an aborted update again.
2. Available everywhere a Rollout is shown: the Rollouts table (`:rollouts`), a Rollout's
   explain, and Rollout rows of an Argo CD app's resources view. Every other row in that
   view stays change-free (today's flash `changes are made from the object's own table`).
3. Each asks first, naming the Rollout and what will happen; the dialog starts on Cancel:
   - promote, canary: `Promote canary-demo past step 1/8 (20%)?`
   - promote, blue-green: `Promote canary-demo: switch traffic to the new version?`
   - promote, manual pause (`spec.paused`): `Resume canary-demo? (paused by hand)`
   - full promote: `Fully promote canary-demo? skips the remaining 7 steps; all traffic to the new version`
     (blue-green: `Fully promote canary-demo? all traffic to the new version now`)
   - abort: `Abort canary-demo? traffic goes back to the stable version`
   - retry: `Retry canary-demo? starts the update again from the first step`
4. After confirming, a flash says what was requested (`promote of canary-demo requested`),
   and the row/explain updates live as the controller acts (already watched).

## Non-goals

- Restart (`restartAt`), set image, undo/rollback to a revision, scale: still refused on a
  Rollout, with the flash `<action> isn't available for Rollouts` (replacing
  `Rollout actions come later`).
- Rollout actions from an **app's** explain (keys there act on the app: `r` refreshes it).
  They're available from the Rollout's own explain and its row in the app's resources view.
- Analysis-run actions, experiments.

## Anti-goals

- Never act without a confirmation naming the Rollout; never in `--readonly` (including the
  CLI floor); never when a guardrail blocks it.
- Never act on a state the user didn't see: re-read the Rollout right before patching and
  refuse if the action no longer applies (e.g. it resumed or was aborted meanwhile), pinned
  to the `resourceVersion` checked.
- No dependency on the `kubectl argo rollouts` plugin.

## Constraints

- Architecture holds: `App::update` pure, cluster access through `trait Cluster`, tests with
  FakeCluster; `src/model` imports nothing from `app`.
- Works with Argo Rollouts v1.x (status subresource on Rollouts).
- RBAC: needs `patch` on `rollouts/status` (and `rollouts` for a manual-pause resume). A
  Forbidden answer flashes the server's message as a warning; nothing is retried.

## Approaches

- **Chosen: k9s-rs patches the Rollout itself**, as the kubectl plugin does: a new
  status-subresource merge patch in `trait Cluster` (KubeCluster, FakeCluster, Disconnected),
  plus the existing `patch_merge` for `spec.paused`.
- Rejected: calling the `kubectl argo rollouts` plugin (only works where it's installed,
  untestable here, hides what changes).
- Rejected: touching only `spec.paused` (doesn't release a canary waiting at a pause step;
  those pauses live in `status.pauseConditions`).

## Decided (my calls, recorded)

1. **What each action patches** (mirroring the plugin):
   - promote: if `spec.paused` → `spec.paused: false` (main object); if
     `status.pauseConditions` non-empty → status `{"pauseConditions": null}`; both if both.
   - full promote: `spec.paused: false` (main object) if `spec.paused`, then status
     `{"promoteFull": true}` (as the plugin's full promote).
   - promote past an inconclusive analysis (`InconclusiveAnalysisRun`/`AnalysisRunInconclusive`):
     status `{"pauseConditions": null, "controllerPause": false, "currentStepIndex": <i+1>}`,
     with `i` from the fresh read (as the plugin), and the confirmation adds
     ` (skips the inconclusive analysis)`.
   - abort: status `{"abort": true}`.
   - retry: status `{"abort": false}`.
2. **When each is refused** (checked on the object fetched before the dialog, then again on
   each fresh read before a patch; not on the watched row, which doesn't carry the object):
   - promote: not paused (no `spec.paused`, no pause conditions) → `canary-demo isn't paused`.
   - full promote: no update in progress (`currentPodHash == stableRS`, whatever the pause) →
     `canary-demo has no update to promote` (never leave `promoteFull` armed on a finished
     Rollout).
   - abort: no update in progress (same test), or already aborted → `canary-demo has no update
     to abort` / `canary-demo is already aborted`.
   - retry: not aborted → `canary-demo isn't aborted`.
   Refusals are warnings and send nothing.
3. **Keys:** `p` (on pods it stays previous logs), `ctrl-p`, `a`, `r` on a Rollout, per kind
   as `s`/`r` already are for Deployments/Applications; `s`, `ctrl-l` refused with the new
   text. Key grid and `?` help show them on Rollout views/rows only.
4. **Guardrails:** new action names `promote` (covers full promote), `abort`, `retry`.
5. **Re-check:** like Application sync: GET the Rollout just before patching, re-run the
   refusal check on it, pin the patch to its `resourceVersion`; a 409 reads, re-checks and re-pins again (see 10).
6. **Argo CD drift:** status patches cause none. A manual-pause resume changes
   `spec.paused`; if git has `paused: true`, Argo CD (with self-heal) may pause it again —
   accepted, and visible live.
7. **Remote apps:** Rollout rows of an app on another cluster keep today's flash
   (`… is in cluster <dest>, not this one`).
8. **An aborted Rollout** refuses promote and full promote: `canary-demo is aborted; retry it
   first` (the plugin would patch anyway; pushing a version the user just aborted to more
   traffic is the wrong default).
9. **Promote (or full promote) with `spec.paused` and a status change** sends two patches: `spec.paused`
   first, then the status. Each is preceded by its own fresh read, re-check and
   `resourceVersion` pin. If the second fails, the flash says what was done and what wasn't
   (`canary-demo resumed, but its pause step wasn't cleared: <reason>`; full promote:
   `canary-demo resumed, but its full promote wasn't requested: <reason>`), a timeout of either
   request included. The status patch is sent only if the step and pause reasons are still
   those read before the resume; otherwise that is the reason (`… changed since you
   confirmed; try again`).
10. **Conflicts:** the controller rewrites status often, so a 409 is normal. Each patch
    re-reads, re-checks and re-pins up to 3 attempts in all; after that a warning
    `canary-demo kept changing; try again`. Never an unpinned retry: a read without a
    `resourceVersion` is refused, nothing sent.
11. **Dialog step numbers** use the same convention as the table and the plugin
    (`currentStepIndex/steps`, `step 1/8`). With no steps, or past the last one, the canary
    text is `Promote canary-demo?`.
12. **Blue-green "paused"** means a `BlueGreenPause` pause condition (or `spec.paused`); the
    same not-paused check applies.
13. **Keys:** `a` and `ctrl-p` are unbound in tables and explain today; the builder confirms
    no collision in the explain and app-resources views before binding.
14. **Changed since confirmed:** before the first patch, if the fresh Rollout would ask
    another question than the one confirmed (e.g. paused again at a later step), the action
    is refused with `canary-demo changed since you confirmed; try again` (a warning), nothing
    sent.
15. **Explain:** an action asked from a Rollout's explain gathers its report again 2 s after it
    went through (the explain isn't live). There `r` is retry; refused because the Rollout
    isn't aborted, it refreshes the report as well.

## Verification

- Dev cluster: a temporary canary app (argoproj/rollouts-demo `examples/canary`) paused at
  step 1: promote → step advances; full promote → Healthy at 100%; abort → Degraded/aborted,
  traffic to stable; retry → canary starts again; `--readonly` refuses all; each from the
  Rollouts table, the app's resources view, and the Rollout's explain.
- The user's cluster: no actions taken by me unless asked (the `canary-demo` app there is
  theirs to try it on).

## Left to the builder

- How the status patch is exposed in `trait Cluster` (a subresource argument or a separate
  method) and its FakeCluster recording.
- Detecting "update in progress" from Rollout status (`currentPodHash` vs `stableRS`,
  `phase`), reusing `rollout_summary` where possible.
- Exact help/grid wording, within the existing key-grid rules.
