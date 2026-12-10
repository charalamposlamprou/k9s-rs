# M20: Argo CD done properly (and Argo Rollouts, read side)

Status: design. Approach A was approved 2026-12-10. The user asked for the investigation to be done from their own cluster: Argo CD v2.13.2, app-of-apps with `root-app` and 12 apps, Argo Rollouts installed, no Flux.

## Why

The user runs Argo CD and Argo Rollouts. Today k9s, sofka and k9s-rs all list Applications with NAME, SYNC and HEALTH, plus REVISION and AUTO-SYNC in sofka. None of them answers the questions an Argo user opens the UI for:

- what this app manages, and which of those resources is the problem;
- why an app is OutOfSync, Degraded, or failing to sync;
- a refresh or sync without leaving the terminal.

Two findings from the recon on the user's cluster:
- sofka's explain says "exposes no Ready condition to assess";
- k9s-rs's explain says "No problems found".

Both are blind to Applications.

The data is all on the Application object:
- `status.resources[]`, with per-resource `status` (sync), `health.status` and `health.message`;
- `status.operationState` (phase, message, start and finish times, `syncResult.resources[]` with each resource's status and message);
- `status.conditions[]` (ComparisonError, SyncError, InvalidSpecError, and so on);
- `status.sync` (status, revision, comparedTo), `status.health`, `status.history[]`, `status.summary` (images, externalURLs), `status.reconciledAt`;
- `spec.source` or `spec.sources`, and `spec.syncPolicy` (automated, prune, selfHeal, syncOptions).

## Goals

1. **Applications table:**
   - columns: SYNC, HEALTH, REVISION (short), AUTO-SYNC (`on`, `on+prune`, `on+prune+heal`, `off`), LAST SYNC (the operation phase plus its age, e.g. `Succeeded 23m`, `Failed 2m`, `Running 5s`), and MESSAGE (the condition or operation message, cut short);
   - row health: Degraded, a failed operation or an error condition is Error; OutOfSync, Progressing or Missing is Warn; Suspended is Done.
2. **`enter` on an app** opens its **managed resources** as a table, from `status.resources`:
   - columns KIND, NAMESPACE, NAME, SYNC, HEALTH, MESSAGE, with problem rows first, then kind and name;
   - `enter`, `d`, `y`, `X` and `l` on a row act on the real object, as everywhere else;
   - resources that are Missing (not created yet) stay listed with their state;
   - the app-of-apps case: a child Application row opens that app's resources.
3. **Explain for an Application**, a new rule set in `src/model/explain.rs`:
   - **Headline:** `Application/x is OutOfSync and Degraded (revision 75e500a)`, or `is Synced and Healthy …`.
   - **Conditions:** each error condition is a finding (Error), with its message.
   - **Last operation failed or errored:** a finding with `operationState.message`, plus each failed `syncResult` resource (`Deployment apps/web: one or more objects failed to apply …`).
   - **Operation running for over 5 minutes:** a Warn `sync running for 12m`, with the phase and message. (The 5-minute threshold is the builder's call, recorded.)
   - **OutOfSync:** a finding listing the OutOfSync resources (kind, namespace, name), at most 10 and then `… and N more`. Also whether auto-sync is off, since then nothing will fix it by itself.
   - **Degraded and Missing:** a finding per resource whose health is not Healthy, Progressing or Suspended, with its health message. For a Deployment, StatefulSet, DaemonSet, Rollout or Pod, **reuse the existing workload and pod explain** for that object, summarised to its top finding and its detail lines, so the answer goes all the way down. Example: `Rollout apps/microservice-a Degraded`, then `pod …: crash loop … last output: …`. At most 3 deep explains per app explain, to stay fast.
   - **Healthy:** "No problems found", with the last sync (phase, revision, how long ago) as an info line.
   - **Evidence:** the Application's own warning events, and the resources' when cheap.
   - **Speed:** explain of a healthy app stays fast, with no extra fetches beyond the Application itself.
4. **Actions** on an Application, from the table and from explain:
   - **Refresh** `R`: patches the annotation `argocd.argoproj.io/refresh: normal`. Shift for a hard refresh uses `hard`. Exact keys are the builder's call within the key-grid rules.
   - **Sync** `s`: patches `operation` with `sync` (revision from `spec.source.targetRevision`, `prune` as the sync policy says, and the syncOptions). Refused with a message when an operation is already running.
   - **Terminate a running operation:** patches `status.operationState.phase` to `Terminating`, as the `argocd app terminate-op` CLI does.
   - **Rules for all three:** a confirmation dialog showing what will happen, refused in read-only, and guardrail actions `refresh`, `sync` and `terminate` (new names in the guardrail config).
   - **Feedback:** after an action the row updates live, since it is watched. A flash says what was requested.
5. **Argo Rollouts, read side:**
   - **Rollouts table** columns: DESIRED, CURRENT, UP-TO-DATE, AVAILABLE, STRATEGY (canary or blueGreen), STEP (`3/8`), WEIGHT (canary), PHASE (Healthy, Progressing, Paused, Degraded, Aborted), MESSAGE.
   - **Explain for a Rollout:** paused (by a step or manually, and why); aborted (`status.abort`, message); degraded, with the failing pods via the existing pod explain; a failed AnalysisRun (which metric failed and its measurements, from the AnalysisRun status); and the canary or stable ReplicaSets.
   - A Rollout behaves like a workload: `enter` opens its pods, and logs, `X` and so on work.
6. **Discovery:** all of this switches on only when the `argoproj.io` kinds are served. A cluster without Argo is unchanged.

## Non-goals

- **No diff, manifests, history or rollback.** They need Argo CD's API server, which means a separate login; that's approach C, a later project.
- **No Flux in M20.** The user doesn't run it. The design leaves room for it: a per-kind rules and actions table, so Flux Kustomizations and HelmReleases can be added later in the same way.
- **No Rollouts actions** (promote, abort, retry, restart) in M20. They come in a later step.
- **No ApplicationSet logic** beyond what the generic table already shows.

## Anti-goals

- Explain must never guess a cause it can't see. When Argo gives no message, say what's known (status and health) and stop.
- No action without a confirmation that names the app and what will happen. Read-only refuses with a message.
- No polling Argo CD's API or the repo. Everything comes from Kubernetes objects that are already watched or read.

## Constraints

- The existing architecture holds: `App::update` stays pure, cluster access goes through `trait Cluster`, tests use FakeCluster, and every change is tested.
- It works on Argo CD v2.x and Applications with `spec.source` or `spec.sources` (multi-source).
- Speed: the Applications table stays a normal watched table. Explain fetches stay bounded (deep explains capped at 3, with timeouts).
- Security: no secrets displayed (Application objects can reference repo credentials by name only; nothing is decoded).

## Approaches

- **A, approved: Argo CD done properly.** Columns, the managed resources view, explain down to the failing pod, refresh, sync and terminate, and Rollouts read side. It uses only Kubernetes objects.
- **B: the original minimum.** Columns plus refresh and sync. It stops where k9s and sofka stop, so it was rejected.
- **C: A plus the Argo CD API server** (diff, history, rollback). Most complete, but it needs Argo CD login handling. Deferred to a later project.

## Verification

- **Dev cluster.** `scripts/dev-cluster.sh argo` installs Argo CD and Argo Rollouts on the kind dev cluster, from pinned manifests, and creates apps that are healthy and broken in each way:
  - **OutOfSync with auto-sync off:** edit a managed resource by hand.
  - **Degraded:** an app whose Deployment crash-loops.
  - **Sync failed:** a manifest the API server rejects.
  - **ComparisonError:** a bad repo path or unreachable revision.
  - **Missing:** a resource not created.
  - **Rollouts:** one paused at a step, and one aborted with a failed analysis.

  Apps use a public git repo, or a local in-cluster git server if a public one can't produce every case. That choice is the builder's.
- **The user's cluster is read-only.** No actions are taken on the user's apps without asking.

## Left to the builder

- exact key bindings, within the key-grid rules;
- column widths and the order of tie-breaks;
- the "running too long" threshold;
- how the managed-resources view is fed: from the watched Application, re-projected on each update;
- the source of the dev-cluster scenario apps.

## Decisions from the builder check (my calls, recorded)

1. **Sync revision.**
   - Sync behaves like the Sync button in the Argo CD UI and `argocd app sync`: it syncs to each source's `targetRevision`, so a branch or `HEAD` takes its newest commit.
   - Multi-source apps send `revisions[]` in step with `sources[]`.
   - The patch sets `initiatedBy.username: "k9s-rs"` and keeps `syncPolicy.retry` when set.
   - The confirmation shows the app, the target revision(s), and whether prune is on.
2. **Patch mechanism.**
   - `trait Cluster` gains `patch_merge(kind, ns, name, json)`, a JSON merge patch, implemented for KubeCluster, FakeCluster and Disconnected.
   - It's used for refresh (`metadata.annotations`, which works when there are no annotations yet), sync (`operation`), and terminate (`status.operationState.phase: Terminating`; v2.x Applications have no status subresource, so a plain patch works).
3. **Running operation.** Both checks apply:
   - The watched row is checked first: an operation is already running, so sync is refused with a message.
   - The server's Conflict, or an "another operation is already in progress" error, is mapped to the same message.
4. **The managed-resources view.**
   - It's a pushed view with a breadcrumb (`applications(argocd) › microservice-a`), and `esc` returns to the table.
   - Rows resolve their kind through discovery, by group, version and kind.
   - On a Missing row, or a kind discovery doesn't know, `enter`/`d`/`y`/`X`/`l` flash `<kind>/<name> doesn't exist yet` or `unknown kind <kind>` and do nothing else.
5. **Discovery per kind.**
   - The Application features switch on when `applications.argoproj.io` is served. The Rollout features switch on when `rollouts.argoproj.io` is served.
   - Applications are read in whatever namespaces they live in. `-A` works, and nothing is pinned to `argocd`.
6. **Rollouts as workloads.**
   - A Rollout finds its pods by `spec.selector`, so `enter`, logs and pod explain work. Its ReplicaSets are found by owner reference.
   - In M20, `scale`, `restart` and `rollback` are refused on a Rollout with a flash (`Rollout actions come later`), so nothing built for Deployments is applied to a Rollout by mistake.
7. **Explain timeouts.**
   - Each extra fetch has 2 s, and the whole explain has the existing 20 s.
   - A partial result shows what it has, plus an info line `some details timed out`.
   - The headless `k9s-rs explain` gets the same Application and Rollout rules.
8. **LAST SYNC and row health.**
   - Only the latest `operationState` counts.
   - With no operationState, LAST SYNC is `-`.
   - A Failed latest operation makes the row Error until a later operation succeeds.

## Accepted deviations (recorded at M20 verification)

1. **App-of-apps children.** Explain on an app-of-apps lists its child Applications (one list per namespace, 2 s), because Argo CD 2.x does not record a child's health in the parent. A healthy app without children still fetches nothing extra.
2. **Deep-explain budget.** Each deep explain gets 5 s (its inner fetches keep 2 s each), and the total stays within the 20 s.
