# History for workloads and Helm releases

Status: design. Approach chosen by the user on 2026-12-11 ("proceed"); Helm included
at the user's request.

## Why

To find what broke, the user wants "what ran, and when" beyond Argo CD apps (v0.34 `h`).
Their own `microservice-a`/`-b` are Argo Rollouts; Argo history says which commit, the
workload's history says which image actually ran and whether that revision was aborted.
Helm releases are included for clusters that use `helm install` (the user's work).

## Goals

1. **`h` on a Rollout, Deployment, StatefulSet or DaemonSet** — in its table, its explain,
   and its row in an Argo CD app's resources view — opens its history as a pushed table
   (`rollouts(apps) › microservice-a › history`), newest first, live:
   | Kind | From | Columns |
   |---|---|---|
   | Rollout | owned ReplicaSets, `rollout.argoproj.io/revision` | REVISION, CREATED, IMAGES, PODS, STATE |
   | Deployment | owned ReplicaSets, `deployment.kubernetes.io/revision` | REVISION, CREATED, IMAGES, PODS, STATE |
   | StatefulSet / DaemonSet | owned ControllerRevisions, `.revision` | REVISION, CREATED, IMAGES, STATE |
   - IMAGES: the pod template's container images (`nginx:1.27.3`; several: first `+N`;
     init containers not shown).
   - PODS: `ready/replicas` of that ReplicaSet (`0/0` for old ones).
   - STATE: Rollout `stable` (= `status.stableRS`), `canary` (= `status.currentPodHash`
     when it differs from stable), `aborted` (the canary of an aborted Rollout), else `old`;
     Deployment `current` (revision = the Deployment's revision annotation) else `old`;
     StatefulSet `current` (= `status.updateRevision`; `status.currentRevision` too while
     rolling), DaemonSet `current` (highest revision) else `old`. The current/stable row
     gets the `●` lead, as in Argo history.
   - `c` copies the row's images (one per line, the message shows them).
2. **`:helm`** lists Helm releases (latest revision of each), in the current namespace or
   all with `-A`: NAME, NAMESPACE, REVISION, STATUS, CHART (`name-version`), APP VERSION,
   UPDATED; live. `enter` or `h` opens a release's history: REVISION, UPDATED, STATUS,
   CHART, APP VERSION, DESCRIPTION (Helm's own, e.g. `Upgrade complete`), newest first,
   `●` on the deployed one.
3. **Explain line** for a workload that isn't fine (where explain doesn't say "No problems
   found"): an info line that doesn't count, `last change 12m ago: revision 5 (nginx:1.27.3);
   before: revision 4 (nginx:1.27.2)`. Only one revision → no `before`; none → no line.

## Non-goals

- Rollback or any write (Deployment `ctrl-l` rollback already exists and is unchanged).
- Diffs between revisions; Helm values, manifests, notes or hooks.
- ReplicaSets/ControllerRevisions as targets of other actions from the history view
  (object keys do nothing there, as in Argo history).

## Anti-goals

- **Never show, keep or log Helm values or any other release content.** A release record is
  decoded in memory only to take `chart.metadata.name`, `.version`, `.appVersion`, `info.status`,
  `info.description`, `info.last_deployed`; the rest is dropped at once. Nothing decoded is
  logged, even at debug level. YAML/describe of the release Secret is unchanged (Secrets stay
  hidden as today).
- No calls to `helm` or `kubectl`; no network beyond the Kubernetes API.
- No standing watch when no history view or `:helm` is open (explain does one bounded list, see decision 7).

## Constraints

- Architecture as everywhere: `App::update` pure, `trait Cluster`, FakeCluster tests,
  `src/model` imports nothing from `app`. Works with `--readonly`.
- Helm v3 storage: Secrets (default) and ConfigMaps with label `owner=helm`, labels `name`,
  `version`, `status`; record = base64 (plus the Secret's own base64) of gzip of JSON.
- RBAC: a user who can't list Secrets sees `:helm` refuse with the server's reason; workloads'
  history needs list/watch on ReplicaSets or ControllerRevisions in that namespace.

## Approaches

- **Chosen: read each kind's history from the objects that hold it**, in the same `h` view,
  plus a `:helm` release list.
- Rejected: shelling out to `helm history` / `kubectl rollout history` (tools may be
  missing, untestable here, slower).
- Rejected: history only inside explain (not scrollable or copyable).

## Decided (my calls)

1. Owned objects are matched by owner reference uid (not only by labels), in the workload's
   namespace.
2. A Deployment's ReplicaSets without a revision annotation are skipped.
3. Helm: the latest revision per (namespace, release) is the highest `version` label;
   records that fail to decode show `-` for chart and app version, never an error storm.
4. `:helm` decodes only the latest record of each release; a history view decodes its
   release's records when opened (Helm keeps 10 by default).
5. Remote app rows (another cluster) keep their existing flash.
6. **Order and time:** rows are sorted by revision, newest first. CREATED is the object's own
   creation time, so after a rollback (Kubernetes reuses the old ReplicaSet with a new revision
   number) it can be older than the row below it — that's the truth and is kept.
7. **Explain line source:** a one-shot list of the owned objects during explain's gather
   (2 s, inside explain's existing time limits), not a standing watch; "no cost" means no
   standing watch outside an open view. Text: `last change: revision 5 (nginx:1.27.3), 12m ago;
   before: revision 4 (nginx:1.27.2)`; when the latest revision's object is older than the
   previous one's (a rollback), `12m ago` becomes `rolled back`.
8. **Blue-green Rollouts:** STATE `active` (= `status.blueGreen.activeSelector`), `preview`
   (= `previewSelector` when it differs), `aborted` (the canary/preview of an aborted Rollout),
   else `old`; a scaled-down ReplicaSet still within `scaleDownDelaySeconds` is `old` (PODS shows
   its count).
9. **Helm sources:** watch Secrets with `owner=helm`; also ConfigMaps with `owner=helm` when
   allowed — a Forbidden ConfigMap watch is ignored silently (Secrets are Helm's default).
   The same (namespace, name, version) in both: the Secret wins. STATUS comes from the
   `status` label (no decoding); decoding is only for CHART, APP VERSION, UPDATED and
   DESCRIPTION. Gzip is detected by its magic bytes, as Helm does; the Secret's API base64 is
   one layer, Helm's own base64 the second (ConfigMaps: only Helm's).
10. **Uninstalled releases** (kept with `--keep-history`) are hidden from `:helm`, like
    `helm list`; their records still show in a history view if opened from elsewhere — no, there
    is no other entry point, so they are simply not shown.
11. **Key:** the existing `h` action becomes a general "history" action dispatched by kind. In an
    Argo CD app's resources view: on a child app row → that app's history; on a workload row →
    that workload's history; otherwise the app's own.
12. **ControllerRevision images:** read from `data.spec.template.spec.containers`; missing or
    unparseable → `-`.
13. **Truncation:** no notice in the view; the README says Kubernetes and Helm keep about 10
    revisions by default (`revisionHistoryLimit`, `--history-max`).

## Left to the builder

- How the history views are fed (watch the owned kind in the namespace and filter by owner
  uid, re-projected; or the existing secondary-watch pattern).
- Where `:helm` lives in the command table and help; column widths; key grid text.
- Tests per kind from real-shaped objects (incl. a Rollout with stable/canary/aborted, a
  rolling StatefulSet, a Helm record with values that must not appear anywhere in output or
  logs), and the explain line.
