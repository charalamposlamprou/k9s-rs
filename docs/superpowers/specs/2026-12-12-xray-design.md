# M17 Xray: relations as a tree, both ways

Status: design. Approach A chosen by the user on 2026-12-12 ("ok go"), after a read-only look at
k9s's Xray on their cluster (ideas only).

## Why

The user wants to see relations between objects. k9s's Xray shows workload → pods → containers
→ the ConfigMaps/Secrets/ServiceAccounts they use, but only downwards, skips ReplicaSets, and
knows nothing of Argo Rollouts or Argo CD apps (the user's `apps` namespace showed nothing).

## Goals

1. **Open it:** `x` on a table row (also a resource among an Argo CD app's), or `:xray <kind> [<ns>|all]` (a forest: one tree per object of
   that kind in the namespace). A pushed view, breadcrumb `<kind>(<ns>) › <name> › xray`, `esc`
   back.
2. **Downwards from a workload** (Deployment, StatefulSet, DaemonSet, ReplicaSet, Rollout, Job,
   CronJob, Pod): owner chain down to pods via owner references (Deployment/Rollout →
   ReplicaSets → Pods; StatefulSet/DaemonSet/Job → Pods; CronJob → Jobs → Pods); ReplicaSets
   labelled `(stable)`/`(canary)`/`(active)`/`(preview)`/`(old)` for Rollouts and
   `(current)`/`(old)` for Deployments, old empty ReplicaSets collapsed by default; under each
   pod its containers (init containers marked), and what each container uses (ConfigMaps and
   Secrets from `env`/`envFrom`/volume mounts); pod-level uses (ServiceAccount,
   `imagePullSecrets`, PVCs, volumes not mounted by a listed container). The Services whose
   selector matches the workload's pods appear directly under the workload.
3. **From an Argo CD Application:** the app at the top, its managed resources under it (from
   `status.resources`), each workload expanding as in 2. Apps on another cluster list their
   resources without expanding.
4. **Upwards ("used by") from a Secret, ConfigMap, PersistentVolumeClaim or ServiceAccount:**
   the object at the top, then every pod in its namespace that references it (how: `env`,
   `envFrom`, `volume`, `imagePullSecrets`, `serviceAccount`), each followed by its owner chain
   up to the top workload (`Pod → ReplicaSet → Deployment`). None → `not used by any pod in
   <ns>`.
5. **Every node** shows kind, name and its state (ready counts for workloads/pods, phase/reason
   when not healthy) in the table health colours. `enter` opens the object as elsewhere (pods →
   containers, workloads → pods, others → YAML), `X` explains, `d`/`y` describe/YAML, `l` logs on
   a pod or container; `space` collapses/expands a node, `ctrl-z` shows faults only (nodes
   with an unhealthy descendant), `r` refreshes, `/` filters by name.

## Non-goals

- A whole-cluster graph, Ingress/NetworkPolicy/HPA relations, CRDs other than Rollouts and
  Applications, live updating (snapshot + `r`).
- Any write action from the tree (the usual write keys stay in the object's own table).

## Anti-goals

- Never show Secret values (names only; the tree reads pod specs, not Secrets' data).
- No copying of k9s visuals (its emoji icons, layout): k9s-rs uses plain text kind tags and the
  existing tree-line/colour style.
- No standing watch; fetching only when the view is opened or refreshed.

## Constraints

- Architecture as everywhere: a pure model builds the tree from fetched objects (`src/model`),
  fetching via `trait Cluster` (bounded lists, one per kind needed, in the namespace, 5 s),
  FakeCluster tests, `App::update` pure. Works with `--readonly`.
- Must stay quick on the 1,500-pod benchmark namespace shapes: one pod list per namespace,
  matching in memory.

## Approaches

- **Chosen (A):** a two-way tree (down from workloads/apps, up from Secrets/ConfigMaps/PVCs/
  ServiceAccounts), with the ReplicaSet level, Rollouts and Argo apps.
- B: a flat "related" page per object (owned by / owns / uses / used by / selected by) — simpler
  but loses the chains.
- C: tree for workloads + flat page for the rest — two views to learn.

## Decided (my calls, from the builder check)

1. **"Used by" scans workload templates too, not only pods**, so a Deployment scaled to 0, a
   suspended CronJob or a finished Job still shows as a user (otherwise a Secret would look safe
   to delete when it isn't). Users are listed as the top workload (with `0 pods` when scaled
   down), then its running pods under it; bare pods appear on their own.
2. **What counts as "uses":** `env[].valueFrom.{configMapKeyRef,secretKeyRef}`, `envFrom`,
   volumes `configMap`, `secret`, `persistentVolumeClaim`, `projected` (its `configMap`/`secret`
   sources), CSI `nodePublishSecretRef`, `imagePullSecrets`, `serviceAccountName`, and generic
   ephemeral volumes (PVC `<pod>-<volume>`). Other volume types are ignored.
3. **Noise:** the auto-injected `kube-api-access-*` token volume is hidden; "used by" on a
   ServiceAccount named `default` groups users by workload and caps at 50 with `… and N more`.
4. **Roles** come from the same rules as `h` history (Rollout `status.stableRS`/
   `currentPodHash`, blue-green `activeSelector`/`previewSelector`; Deployment revision
   annotation). A `workloadRef` Rollout reads its template from the referenced Deployment. No
   Rollouts CRD, or the list is forbidden → Rollouts simply don't appear.
5. **Services** attach under a workload when their selector matches at least one of its pods;
   when it matches only one ReplicaSet's pods, the Service is shown under that ReplicaSet
   (e.g. a canary Service). Empty selector and `ExternalName` Services are skipped.
6. **Argo CD apps:** resources are fetched per namespace they live in (one list per kind per
   namespace, bounded); cluster-scoped resources are listed, not expanded; apps on another
   cluster (`remote_cluster`) list without expanding; child apps of an app-of-apps show as
   apps, collapsed, and expand (fetch) when opened with `space`.
7. **Owner chain upwards** walks owner references through the kinds k9s-rs fetches
   (ReplicaSet, Deployment, Rollout, StatefulSet, DaemonSet, Job, CronJob); an owner of another
   kind ends the chain as `<Kind>/<name>`; a mirror pod shows `static pod on <node>`.
8. **`/`** keeps the ancestors of matches; **`ctrl-z`** keeps nodes whose own or descendants'
   health is Error or Warn (the table rules); keys on non-object nodes (`… and N more`, `none`)
   do nothing and flash `nothing to open here`.
9. **Keys:** the tree has its own keymap: `space` collapse, `r` refresh, `ctrl-z` faults,
   `enter`/`X`/`d`/`y`/`l`, `/`, `esc`. `x` opens Xray only from resource tables of the
   supported kinds and from an Argo CD app's resources (a resource of a supported kind in
   this cluster; a child app opens its own tree; a remote, missing or other-kind row says
   why); it stays Reveal in text views; no write keys in the tree. *(Amended 2026-12-12 after
   the branch review: the app's resources view was added.)*

## Left to the builder

- Tree rendering widget (reuse table/document infrastructure where it fits), node sorting
  (problems first, then name), exact collapse defaults beyond old ReplicaSets.
- Which lists to fetch per root kind; caps for very large namespaces (truncate with
  `… and N more` rather than slow down).
