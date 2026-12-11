# Argo CD drift: what changed outside git, without a login

Status: design. Option B (no Argo CD login) and approach A (a diff view plus a summary in
explain) chosen by the user on 2026-12-11.

## Why

When an Argo CD app is OutOfSync, the user wants to see **what is different**: which field,
what Argo CD set, and what it is now. A full git-vs-live diff needs Argo CD's API (a login);
the common cause — someone changed a resource by hand — can be shown from Kubernetes alone,
because Argo CD's (client-side) apply leaves the applied manifest on each object in the
`kubectl.kubernetes.io/last-applied-configuration` annotation (confirmed on the user's
`microservice-a`).

## Goals

1. **`D` (drift)** on a row of an Argo CD app's resources view opens a text view of that
   resource's drift (`drift: Rollout canary-demo/canary-demo`), one block per differing field:
   ```
   spec.template.spec.containers[name=canary-demo].image
   -  argoproj/rollouts-demo:yellow      (what Argo CD applied)
   +  argoproj/rollouts-demo:blue        (live now)
   ```
   - Fields Argo CD set whose live value differs → `-` applied / `+` live.
   - Fields Argo CD set that are gone live → `-` applied / `+ (removed)`.
   - After a comparison (drift or no drift), a last line says: `Only fields Argo CD set are
     compared; fields added by hand aren't shown.`
   - No drift → `No drift in the fields Argo CD set.` (plus the same last line).
   - The view is a normal document view (`/` search, `w` wrap, `esc` back); it is fetched once
     when opened, `r` refreshes it.
2. **Explain summary:** in an app's explain, under the OutOfSync finding, each listed
   OutOfSync resource with drift gets `<name>: 2 fields changed outside git (image, replicas)`
   (field names = last path segment, at most 3 then `+N`); without a record:
   `<name>: no record of what Argo CD applied`. `D` on such a line (an explain finding whose
   evidence is that resource) opens the same drift view.

## Non-goals

- Git-vs-live when git changed but the app isn't synced yet (use `h` and its compare link).
- Server-side-apply apps' `managedFields` (they have no annotation): the view says
  `Argo CD didn't leave a record of what it applied (server-side apply?); nothing to compare.`
- Any write (no sync-from-here, no revert).

## Anti-goals

- **Never show Secret values.** For a Secret, only field paths are listed
  (`data.password changed`), never the applied or live value, decoded or not.
- No false drift from Kubernetes normalisation: quantities compared by value (`500m` = `0.5`,
  `1Gi` = `1024Mi`), numbers vs numeric strings where Kubernetes converts them, and lists of
  objects with a `name` key (containers, env, ports, volumes, volumeMounts…) matched by name,
  not by position.
- No network beyond one GET of the resource per opened view, and bounded GETs for explain.

## Constraints

- Architecture as everywhere: pure model diff (`src/model`), fetch via `trait Cluster`,
  FakeCluster tests, `src/model` imports nothing from `app`. Works with `--readonly`.
- Remote apps' rows keep their existing flash (the resource is on another cluster).

## Approaches

- **Chosen (A):** a `D` drift view per resource, plus one summary line per resource in explain.
- B: only summary lines in explain (no full view) — rejected by the user.
- Rejected: a full YAML diff of live vs applied (mostly Kubernetes defaults and status: noise).

## Decided (my calls)

1. `D` is unbound today; it works on local rows of an app's resources view (any row: a Synced
   row normally shows "No drift…") and on explain findings whose evidence is a managed
   resource. Elsewhere it does nothing.
2. Explain computes drift for at most 5 OutOfSync resources, 2 s each, in parallel with its
   other fetches; more → no summary for the rest (the existing OutOfSync list is unchanged).
3. Long multi-line string values (e.g. ConfigMap data) are shown as a line diff (`-`/`+` per
   changed line), not two full blobs; single-line values over 200 characters are cut with `…`.
4. Path notation: dots for maps, `[name=x]` for name-keyed lists, `[i]` otherwise.
5. **Subset comparison:** only keys present in the applied manifest are walked; an applied
   `null`, `{}` or `[]` equals an absent live field (so `creationTimestamp: null`,
   `status: {}`, `resources: {}` never show).
6. **Argo CD's `ignoreDifferences`** on the Application (`jsonPointers`, and `kind`/`group`/
   `name`/`namespace` scoping) are applied, as are the system-level defaults only when they're
   on the Application; `jqPathExpressions` and `managedFieldsManagers` can't be applied here, so
   the view then adds `Some of this app's ignore rules can't be applied here; Argo CD may not
   count all of this as drift.`
7. **Who wrote the record:** `managedFields` tells which manager last wrote the annotation. If it
   wasn't Argo CD (`argocd-controller`), the view says `Last applied by <manager> at <time>, not
   by Argo CD: the comparison is against that.`; otherwise `Last applied by Argo CD at <time>.`
8. **Other OutOfSync cases:** missing live (404) → `<Kind>/<name> doesn't exist live: Argo CD
   will create it.`; live but Argo CD marks it requiresPruning →
   `Not in git: Argo CD would prune it.`; no drift on an OutOfSync resource → the "No drift" line
   adds `git may have changed since the last sync (h shows the history).`
9. **No annotation:** if `managedFields` shows `argocd-controller` with operation `Apply` →
   `Argo CD applies this with server-side apply; there's no record to compare.`; otherwise the
   generic `No record of what was applied (server-side apply, Replace, or an object too large
   for the annotation); nothing to compare.`
10. **Normalisation only where Kubernetes normalises:** quantities only under
    `resources.{limits,requests}`, `capacity`, `hard`, `storage`; int-or-string only for known
    port fields (`port`, `targetPort`, `containerPort`); never inside `env`, `args`, ConfigMap
    `data`, or other free strings.
11. **List keys:** `name` where every element has a unique `name`; Service/container ports by
    `port`/`containerPort` plus `protocol`; everything else positional. Same heuristic for CRDs.
12. **Secrets:** values never shown (applied or live, `data` or `stringData`). Applied
    `stringData` is compared to live `data` by encoding it, so it never shows as a false
    "(removed)". Non-Secret values (env, ConfigMap data) are shown as the YAML view already does.
13. Argo CD's own tracking label/annotation are inside the record and compare equal; a tracking
    method change would show as drift, which is true.

## Left to the builder

- The exact name-keyed list set (start from Kubernetes' strategic-merge keys: `name` for
  containers/initContainers/env/ports/volumes/volumeMounts, `containerPort` fallback, etc.).
- Quantity parsing (reuse anything existing in the codebase).
- Tests: image change, replicas change, removed field, name-keyed list reordered (no drift),
  quantity normalisation (no drift), Secret (paths only), no annotation, multi-line ConfigMap.
