# Pulses: switch namespace in place; Argo CD apps by destination

Status: design (small change), asked for by the user on 2026-12-13 ("yes do both"), after
v0.45.0. In `pulses(apps)`, "Argo CD apps 0" looked as if there were no apps (they live in
`argocd` and deploy into `apps`), and changing namespace meant leaving Pulses.

## Goals

1. **`0`–`9` in Pulses** switch the namespace scope exactly as in tables: `0` all, `1`–`9` the
   namespaces shown beside the breadcrumb, and the change is the app's current scope as a table
   switch makes it. Pulses re-scopes in place: every tile watch and the events watch stop,
   new ones start for the new scope, the title becomes `pulses(<scope>)`, tiles show `…` until
   counted, focus stays on the same tile kind. `:ns` + `enter` from Pulses behaves the same
   way if tables re-scope that way today (same rule as tables).
2. **Argo CD apps tile by destination:** in a namespace scope, the tile counts the Argo CD
   Applications whose `spec.destination.namespace` is that namespace, wherever the Application
   object lives (usually `argocd`); for that it watches Applications in all namespaces. In the
   all scope it counts every Application, as now. If listing Applications across namespaces
   is refused, it falls back to the Applications in the scope namespace (today's behaviour);
   only if that is refused too does it show `no access`.
   - The tile's title stays `Argo CD apps`; in a namespace scope it reads `Argo CD apps → ns`
     (*call*), so it's clear these are apps deploying into it.
   - `enter` on it opens the `:apps` table in all namespaces filtered to exactly those apps
     (by name, as the warnings' `^name$` filter does, alternated), faults-only on iff the tile
     has Warn or Error rows. In the all scope, as now.
   - Rollouts and every other tile stay by the object's own namespace.

## Non-goals

- No change to `:apps` itself, to the other tiles, or to Pulses' layout beyond the title.

## Anti-goals

- Re-scoping must not leak watches (every old id unwatched; late rows dropped), and must not
  block on a slow or refused list.
- No extra watch when the scope is all (the Applications watch is already all namespaces).

## Approaches

- **Chosen:** Applications watched across namespaces and filtered by destination in the model
  (the destination namespace carried on the row in a field filters/cells don't show, like
  `occurrences`).
- Rejected: one Applications watch per scope namespace (misses apps in `argocd`, the usual
  case); a destination filter on the server (Applications have no field selector for it).

## Left to the builder

The fallback signal from a refused cluster-wide list, tests (FakeCluster: digit switch
unwatches all old ids and opens new scoped watches; focus kept; Argo tile counts by
destination in a namespace scope, all in all scope, fallback on refusal; `enter` filter),
README (Pulses section + keys), help, a snapshot of the `→ ns` title.
