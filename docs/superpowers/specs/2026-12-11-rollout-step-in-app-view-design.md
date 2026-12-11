# A Rollout's canary step in an app's resources view

Status: design (small change). Approach A chosen by the user on 2026-12-11.

## Why

The user follows canary rollouts from Argo CD: Applications → `microservice-a` →
its resources. There, the Rollout row only shows what Argo CD records per resource
(kind, sync, health, a short health message such as `CanaryPauseStep`). Which step
the canary is at, and its traffic weight, are only in `:rollouts`, so the user has
to leave the app to see them. Goal: see the canary's step at a glance where they
already are, live as it advances.

## Goals

- In an app's resources view, a Rollout row's MESSAGE starts with its progress,
  taken from the Rollout object itself (the same `rollout_summary` as `:rollouts`):
  - canary: `canary step 1/3 · 50% · <Argo's message>`;
  - blue-green: `blueGreen · <Argo's message>`;
  - no Argo message: the progress alone.
- Live: the row changes when the canary moves to the next step, without leaving
  and reopening the view.
- The explain headline names the strategy too:
  `Rollout/microservice-a is Paused (canary, step 1/3, weight 50%)`; blue-green
  `Rollout/x is Paused (blueGreen)`.

## Non-goals

- Ready or up-to-date counts on Deployment and other rows (a separate change if wanted).
- New columns; the view keeps KIND, NAMESPACE, NAME, SYNC, HEALTH, MESSAGE.
- Rollout actions (still "Rollout actions come later").

## Anti-goals

- Never show a step that may be stale or from the wrong object: until the Rollout
  has been read, or if it can't be, the row shows Argo's message as today.
- No cost when the app has no Rollouts, when Argo Rollouts isn't installed
  (`has_rollouts()` false), or after the view is closed.

## Approaches

- **A, chosen: watch the Rollouts while the view is open.** When the app's resources
  include Rollouts, the view also watches `rollouts.argoproj.io` in those namespaces
  and fills the Rollout rows from them. Live; one extra watch per namespace, only
  while the view is open.
- **B: re-read the Rollouts on each Application update.** No extra watch, but Argo CD
  doesn't always update the Application when a canary moves between steps of the same
  health (Progressing → Progressing), so the step could lag. Rejected for that.
- Explain only (`X`) was not enough on its own: the user wants it at a glance.

## Decided

- Watch only namespaces that hold the app's Rollout rows; a Rollout added later in a
  new namespace starts a watch there. Watches stop when the view is popped.
- Rows are matched by namespace and name.
- Apps on another cluster (`remote_cluster`) get no watch: their Rollouts aren't on
  this cluster.
- A watch that is forbidden or fails leaves the rows as today, with no error flash
  (the row is still correct, just less detailed).
- Ranking (problems first) and the cursor are unchanged by the overlay.

## Left to the builder

- How the extra watch feeds the view (a second watch owned by the view, merged like
  the child-app health overlay), and how its rows are kept apart from the
  Applications watch.
- The exact separator rendering if `·` is unavailable in the skin (keep it consistent
  with the rest of the UI).
- Tests: a Rollout row before and after its Rollout arrives; a step change updates the
  row; no watch for an app without Rollouts, a remote app, or `has_rollouts()` false;
  the watch stops on `esc`; explain headline with strategy for canary and blue-green.
