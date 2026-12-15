# Changelog

## v0.51.1 — Exit when the terminal goes away; signals quit even without one
- Closing the terminal tab (or losing an ssh/tmux pane) while k9s-rs runs now makes it exit at once. Before, it could keep running in the background at 100% CPU forever, ignoring SIGHUP and SIGTERM.
- SIGTERM and SIGHUP quit k9s-rs within a fraction of a second even when the terminal is already gone (exit 143 / 129; `:q` still exits 0).

## v0.51.0 — Credentials: no login from k9s-rs; the TUI always opens and retries
- k9s-rs no longer logs in for you: `L` and the automatic `aws sso login` are gone, and a credential plugin never gets the terminal.
- Expired or missing credentials no longer stop k9s-rs at startup: the TUI opens on the context with `✗ can't connect` and a line saying what to run — for an AWS SSO profile `AWS credentials expired or missing: run aws sso login --profile P`, else the plugin's own message (now also recognising "error retrieving credentials", "Unable to locate credentials", expired tokens).
- k9s-rs tries again quietly every 10 s, so after you log in in another terminal it connects by itself and keeps your views; port-forwards recover too. A plugin that times out (a browser flow) is retried less often, up to every 10 minutes.

## v0.50.1 — :ctx reads the kubeconfig again when it opens
- `:ctx` reads the kubeconfig again each time it opens (and on `r` in the picker), so a context added while k9s-rs runs — say by `kind create cluster` / `make cluster-up` — shows up without a restart. The kubeconfig is only read.

## v0.50.0 — Contexts: pairs beside real contexts, AWS SSO login, delete what you pick
- `:ctx` lists every cluster that has a user of the same name as a `cluster + user` entry beside your real contexts (not only when the kubeconfig has none), so `make cluster-up` no longer hides your EKS clusters. In memory only.
- An expired AWS SSO session is recognised: the error says `AWS SSO session expired — L runs aws sso login`, and `L` runs it (with the profile from the kubeconfig user) and reconnects, keeping your views. At startup k9s-rs runs `aws sso login` itself and connects; it only exits if the login fails.
- `ctrl-d` in `:ctx` deletes the context you pick from the kubeconfig, after a confirm that lists exactly what goes (never a cluster or user another context still uses) and a backup of every kubeconfig file next to it (`<file>.k9s-rs-<time>.bak`). Refused in `--readonly`; a guardrail can block it. Uses `kubectl config delete-…`.

## v0.49.0 — Reconnect when the kubeconfig moves the cluster
- When the API server keeps refusing, k9s-rs re-reads the kubeconfig (at most every 5 s). If the context now points somewhere else — a kind cluster re-created on a new port, say — it reconnects by itself and keeps your views, namespace, filters and marks: `✓ kubeconfig changed: reconnected to <context> (<server>)`. A context that disappeared from the kubeconfig is said once.
- A watch that loses the server mid-session now notices it (the version check resumes), so the header and badges tell you, and the reconnect above can happen.
- Nothing changes while the cluster answers or the kubeconfig is unchanged; auth errors and credential-plugin failures don't trigger it. The kubeconfig is only read.

## v0.48.0 — A kubeconfig without contexts opens the picker with its clusters
- A kubeconfig without contexts no longer stops k9s-rs with an error. It opens the context picker with each cluster that has a user of the same name (as `aws eks update-kubeconfig` writes them), marked `cluster + user`; `enter` connects. The pair exists only in memory: the kubeconfig is never written.
- With no such pairs, the picker opens empty and says how to add a context; `q` quits.
- `k9s-rs explain` names the `--context` values it can use when there's no context to connect to.

## v0.47.0 — M16 PVC browser: look inside a volume, read-only
- PVC browser: `b` on a PersistentVolumeClaim asks first, then starts a small helper pod that mounts the volume **read-only** at `/data` and opens a shell there (it shows how full the volume is first). Leaving the shell deletes the pod.
- The helper passes Pod Security "restricted" (non-root, no privilege escalation, all capabilities dropped, read-only root, no `fsGroup`). A volume already in use (ReadWriteOnce) is browsed from the same node; a ReadWriteOncePod volume in use, or an unbound claim, is refused with the reason.
- Refused in read-only mode and by guardrails (new action `browse`). New settings `pvc_browser_image` (default `busybox:1.36`, e.g. a private registry at work) and `pvc_browser_root`, per context too.
- The helper is cleaned up on every way out (exit, `esc` while starting, failure, quit); as a backstop it stops itself after an hour. k9s-rs now also cleans up on SIGTERM/SIGHUP, not only ctrl-c.

## v0.46.1 — Pulses: take a namespace (:pulses apps, :pulses all)
- `:pulses` takes a namespace like other commands: `:pulses apps`, `:pulses all` (or `-A`); namespaces complete as you type. On Pulses itself it switches in place. Plain `:pulses` stays in the current namespace.

## v0.46.0 — Pulses: namespace keys, Argo CD apps by destination, newest-event warning counts
- `:pulses`: `0`–`9` switch the namespace right there, as in tables (`0` all; `1`–`9` the namespaces beside the breadcrumb).
- In a namespace, the Argo CD apps tile (`Argo CD apps → apps`) counts the apps that deploy into that namespace on this cluster, wherever the Application lives (usually `argocd`); `enter` opens `:apps` with exactly those apps.
- A warning's `×N` and message now come from its newest event: an unpullable image reads `Failed ×7 … Error: ImagePullBackOff` instead of a sum across the kubelet's three wordings.

## v0.45.0 — M18 Pulses: one screen for how the cluster is doing
- `:pulses` (or `:pulse`): one live screen for how the cluster is doing, in your current namespace scope. A headline (`All healthy`, or e.g. `3 failing · 2 progressing · 1 node not ready`), a tile per kind (Nodes with CPU/memory, Pods with restarts in the last hour, Deployments, StatefulSets, DaemonSets, Jobs, CronJobs, PVCs, and Argo CD apps and Rollouts when installed) counted in the table colours, and the last hour's warnings with repeats folded (`BackOff ×23`).
- `enter` on a tile opens that table already filtered to its problems; `enter` on a warning opens the object it's about. Read-only; its watches run only while the screen is open.
- Event times now follow an event's latest occurrence (`series.lastObservedTime`), so repeating scheduler warnings show when they last happened in `:events` too.

## v0.44.0 — Helm values: hide only what looks like a secret
- Helm values (`v`) and their changes (`D`) now hide only what looks like a secret — passwords, tokens, API keys, client secrets, connection strings, webhook URLs, private keys and similar — and show everything else in clear (env names and values, hosts, memory, flags, tolerations…).
- Secrets are recognised by their key names (in any case or separator style), inside config files and URLs held in values, and by shape (PEM, JWT, known token prefixes like `ghp_`/`glpat-`/`xoxb-`, long random tokens).
- New config option `helm_values`: `"secrets"` (default), `"strings"` (mask every string, as in v0.43) or `"all"` — per context too, e.g. stricter for `*prod*`. `x` still reveals everything.

## v0.43.0 — Helm values: show numbers, booleans and image references
- Helm values (`v`) and their changes (`D`) now show numbers, booleans and image references (`image.tag`, `image.repository`, …) in clear, so `replicas: 3` and an image bump from `1.1` to `2.0` are readable at a glance.
- Every other string value stays masked (`••••`) until you press `x`, and Secret data in manifests stays fully masked.

## v0.42.0 — Helm inspector: manifest, notes, values and changes
- In a Helm release's history (`:helm`, then `enter` on a release), press `m` for the manifest Helm deployed, `n` for the chart's notes, and `v` for the values it was installed with (`a` adds the chart defaults).
- Press `D` to see what changed since the previous revision — values and every object's YAML — or mark two revisions with `space` to compare any pair.
- Values and Secret data stay masked (`••••`) until you press `x` in that view; leaving the view masks them again. Nothing is ever logged.
- In every history view the deployed or current revision is now marked `◆`, so it can't be confused with a marked row (`●`).

## v0.41.0 — Xray: relations as a tree, both ways
- Press `x` on a workload, Service, Argo CD app, Secret, ConfigMap, PVC or ServiceAccount (also from an Argo app's resources) to see its relations as a tree: Rollout/Deployment → ReplicaSets (stable, canary, active, preview, old) → pods → containers → the ConfigMaps, Secrets, PVCs and ServiceAccount they use, with the Services that select them.
- On a Secret, ConfigMap, PVC or ServiceAccount, `x` shows who uses it — including workloads scaled to 0 and suspended CronJobs — so you can tell whether it's safe to change or delete.
- `:xray <kind> [namespace|all]` shows a whole namespace at once; `space` folds, `ctrl-z` shows only problems, `/` filters, `enter`/`X`/`l` work on every node. Secret names only, never their values.

## v0.40.0 — Managed by Argo CD, and :can-i
- Explain on any object managed by an Argo CD app now says so, e.g. `managed by Argo CD app microservice-a (self-heal on): changes made here are undone within seconds`; `enter` on that line opens the app.
- Scale, restart, rollback, delete and edit warn you when Argo CD will undo the change (`Argo CD (self-heal) will undo this.`, or `Argo CD will recreate it.` for a delete), right in the confirmation or at the top of the editor. It only warns; nothing is blocked.
- New `:can-i` shows what you're allowed to do with the current resource type (get, list, delete, exec, logs, port-forward, scale…), and `:can-i delete pods` answers in one line. Works in read-only mode.

## v0.39.1 — Startup: save the last version in the background
- k9s-rs starts a few milliseconds faster again (about 5 ms sooner to the first request on macOS, after an upgrade or on a first start).
- The "updated to …" notice works as before: it shows once after an upgrade, and never on a first start or a downgrade.

## v0.39.0 — What's new, inside k9s-rs
- Type `:whatsnew` (or `:changelog`) to see what changed in each version, newest first, right inside k9s-rs — no internet needed.
- After an upgrade, the first start shows one line: `updated to vX.Y.Z — :whatsnew shows what changed`.
- Every release from now on writes its notes automatically, and the same notes appear on the GitHub release page and in CHANGELOG.md.

## v0.38.0 — See what changed outside git
- Press `D` (or type `:diff`) on a resource of an Argo CD app to see, field by field, how the live object differs from what Argo CD last applied.
- The diff says who last applied the object, respects the app's ignored differences, and never shows Secret values, only which keys changed.
- Explain on an OutOfSync app now notes which resources drifted and which fields changed.
- Needs no Argo CD login and works in read-only mode.

## v0.37.0 — Config help stays current
- The commented help in a new config file now lists every guardrail action, including `promote`, `abort` and `retry`.
- The `[[context]]` help explains how names are matched and that the first matching section wins.
- When you edit the config with `e`, an old, unedited help block is replaced by the current one; everything else in the file is left as it was.

## v0.36.0 — No more context badges
- The `PROD` / `STAGING` badges guessed from context names and the per-environment colors are gone; the context label is one neutral color.
- The `:ctx` picker lists context names in one aligned column.
- Old `badge` and `badge_color` settings are ignored, and `:config` tells you that you can remove them.

## v0.35.0 — History for workloads and Helm releases
- Press `h` on a Rollout, Deployment, StatefulSet or DaemonSet to see its revisions, newest first, with images, pods and state; `c` copies a revision's images.
- Explain on an unhealthy workload now says what changed last, and when a rollback happened.
- New `:helm` lists Helm releases; `enter` or `h` opens a release's history, including the error of a failed upgrade.
- Helm values, manifests and notes are never kept or shown.

## v0.34.0 — Deploy history of an Argo CD app
- Press `h` on an Argo CD app to see what was deployed and when, newest first, with the deploy Argo CD reports as synced marked.
- `c` copies a compare link against the previous different revision (GitHub or GitLab); `C` copies the commit link.
- Explain on an unhealthy app now mentions the last deploy and the one before it.
- The REVISION column no longer shortens tags that merely look like hex.

## v0.33.0 — Promote, abort and retry Argo Rollouts
- Promote past a pause with `p`, promote fully with `ctrl-p`, abort with `a`, and retry an aborted update with `r`, from the Rollouts table, a Rollout's explain, or its row in an Argo CD app.
- Each action asks first, naming the Rollout and what will happen.
- Refused in read-only mode and by guardrails, and with a reason when the action doesn't apply.
- `s` and `ctrl-l` on a Rollout now say scale and rollback aren't available for Rollouts.

## v0.32.0 — Smarter Argo CD app explain
- Explain on an Argo CD app now says where its Rollouts are, for example a canary paused at step 1/8 until promoted.
- It says when auto-sync without self-heal is why drift stays.
- The same output is available from `k9s-rs explain`.

## v0.31.0 — Follow a canary live
- An Argo CD app's resources view shows each Rollout's progress, such as `canary step 1/8 · 20%`, and updates as the canary advances.
- Explain on a Rollout names its strategy and current step.
- Nothing extra is watched for apps without Rollouts.

## v0.30.0 — Argo CD and Argo Rollouts
- New Applications view with sync, health, revision, auto-sync, last sync and message; failing apps show in red.
- `enter` opens an app's resources, problems first; explain follows a broken app down to the cause.
- Refresh, hard refresh, sync and terminate an app, with a confirmation, read-only mode and guardrails honored.
- Argo Rollouts are listed with strategy, step, weight and phase, with explain for paused, aborted or failed rollouts.
- Built from Kubernetes objects alone: no Argo CD login, and nothing changes if Argo isn't installed.

Earlier versions: https://github.com/charalamposlamprou/k9s-rs/releases
