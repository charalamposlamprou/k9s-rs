# Features: k9s-rs 0.39.1 vs k9s 0.51.0 vs sofka 0.28.6

Date: 2026-12-12. This is research only. Ideas may be taken from the other two tools, but never their code, config formats or visuals. k9s is Apache-2.0. sofka is MIT or Apache-2.0 (dual-licensed), and k9s-rs is MIT. Nothing was run against a cluster. The binaries were queried offline (`help`, `info --offline`, `strings`).

The sofka docs were read at the `v0.28.6` tag, which matches the installed binary. Upstream sofka is already at v0.44.1 (2026-12-09), so some "✗" cells for sofka may be out of date. k9s was read from its v0.51.0 README, the k9scli.io topic pages that still exist, and symbol names in the installed v0.51.0 binary.

Legend: ✓ has it · **partial** (what is missing) · ✗ doesn't have it · *(unverified)*: see [Sources](#4-sources).

---

## 1. Matrix

### Navigation & views

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Any kind incl. CRDs, live watches | ✓ | ✓ (polls the UI at a 2 s refresh rate, informers underneath) | ✓ | |
| `:` command with ns, `/filter`, labels | ✓ | ✓ | ✓ | |
| Ranked `:` suggestions / palette | ✓ (10 ranked kinds, aliases, commands, history) | partial (completion only) | ✓ (fuzzy over the catalog, bookmarks, workspaces, commands; RBAC-aware browse) | |
| `:res @context` (cross-context in one command) | ✗ | ✓ (switches context) | ✓ (fuzzy `@ctx` completion) | Useful with several EKS contexts |
| Back/forward/last view (`[ ] -`) | ✓ | ✓ | ✓ (`[ ]`) | |
| Drill-down (workload→pods→containers, node→pods) | ✓ | ✓ | ✓ (+ cronjob→jobs) | |
| Jump to owner | ✓ `J` | ✓ `shift-j` | ✓ `shift-j` | |
| Custom jumps between kinds (config) | ✗ | ✓ (`jumps.yaml`) | partial (`refs`/`children` per CRD in the adjacent view) | |
| Wide columns (`-o wide`) | ✗ (planned M16) | ✓ `ctrl-w` | ✓ `w` | |
| Custom columns / views per kind | ✗ (CRD printer columns only) | ✓ (`views.yaml`, JSONPath) | ✓ (+ metric and threshold columns) | |
| Horizontal column scroll | ✓ (NAME pinned) | partial (moves columns) | ✓ | |
| Sort | partial (fixed keys N A S P C M) | ✓ (+ sort by any column `shift-o`) | ✓ (sort picker, remembered per kind) | |
| Resource cycling (Tab) / workspaces | ✗ | ✗ | ✓ | |
| Namespace favourites | ✓ (`0`–`9`, remembered per context) | ✓ | ✓ (+ `n` picker, recents) | |
| Workloads overview (`:workload`) | ✗ | ✓ *(binary symbol)* | ✗ | |
| Context picker at launch | ✓ `k9s-rs ctx` | ✗ | ✓ `sofka ctx` | |
| Copy name / any cell | partial (name; images and links in history) | partial (name, namespace) | ✓ (`Y` picks any cell) | |
| Global search across kinds and namespaces | ✗ | ✗ | ✓ `:find` | |

### Filtering / search

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Regex / inverse / fuzzy / `-l` | ✓ | ✓ | ✓ | |
| Field selector `-f` (server) | ✗ (`-f` is fuzzy, as in k9s) | ✗ | ✓ | |
| Typed filters (`restarts>=5`, `cpu>500m`, `age<2h`, `&& \|\|`) | ✗ | ✗ | ✓ | |
| Faults only `ctrl-z` | ✓ (any kind) | ✓ | partial (pods only) | |
| Search in YAML/describe (`n/N`) | ✓ | ✓ | ✓ | |

### Logs

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Pod / container / previous logs | ✓ (`p` picks the restarted container) | ✓ | ✓ | |
| All containers of a pod merged | ✓ (time-ordered, coloured prefix) | ✓ | ✓ | |
| Logs of a whole workload / service / marked pods | ✗ (go through the pods) | ✓ (workload) *(unverified in 0.51)* | ✓ (workload, service, marked pods across namespaces) | Canary vs stable pods of a Rollout |
| Resume after a disconnect, exit/restart notices | ✓ | partial | partial (retries while waiting) | |
| Time windows | ✓ (`1`–`5`, `0`) | ✓ (config `sinceSeconds`, `0`–`6`) | ✓ (`T` any duration) | |
| Severity filter / colouring | ✓ (`!`, logfmt/JSON level aware) | ✗ | ✓ (`ctrl-z`) | |
| JSON pretty-print | ✓ `J` | ✗ (community jq plugin) | ✓ `J` | |
| Save logs to file | ✗ | ✓ | ✓ `ctrl-s` | |
| ANSI colour from app | ✗ *(not stated)* | partial | ✓ (mapped to skin) | |
| External log backends | ✗ | partial (Loki/stern plugins) | ✓ (VictoriaLogs) | |

### Shell / exec / debug

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Shell into container | ✓ (native ws, no kubectl) | ✓ (kubectl) | ✓ (kubectl) | |
| Attach | ✗ (planned M16) | ✓ `a` | ✓ `a` | |
| Ephemeral debug container | ✗ | partial (community plugin) | ✓ `:debug`, offered when `sh` is missing | Write: adds to the pod spec, can't be removed |
| Node shell / node debug pod | ✗ | ✓ (feature gate) | ✓ (`:debug` on a node, `:debug-clean`) | Privileged pod |
| File transfer (cp) | ✗ | ✓ *(binary: Transfer/Upload/Download)* | ✓ | |
| PVC browser | ✗ (planned M16) | ✗ (community plugin) | ✓ (existing pod first, else a helper pod) | |

### Port-forward

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Background forwards, `:pf` list | ✓ | ✓ | ✓ | |
| Port picker from the manifest | ✓ | ✓ | ✓ | |
| Error state, header count, row marker | ✓ (`⇄!`, half-close handled) | partial | partial (`●` marker) | |
| Saved / auto-start forwards | ✗ | ✓ (annotation-driven FastForwards) | ✓ (saved, autostart) | |
| HTTP benchmark on a forward | ✗ | ✓ (`hey`) | partial (load-test plugins) | |

### Editing / actions & safety

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Edit / delete / kill / scale / restart | ✓ | ✓ (kill has no confirm) | ✓ (scale any `/scale` CRD) | |
| Bulk marks + range | ✓ | ✓ | ✓ (+ bulk restart/suspend/reconcile) | |
| Cordon / drain | ✓ (kubectl-like, PDB retries) | ✓ | ✓ (options form, multi-node) | |
| CronJob trigger | ✓ | ✓ | ✓ (+ suspend/resume) | |
| Deployment rollback | ✓ `ctrl-l` | ✓ (on ReplicaSets) | ✗ | |
| Set image | ✗ | ✓ | ✓ `i` | Fights GitOps |
| Rollout restart of an Argo Rollout | ✗ | ✗ (plugin) | ✗ | |
| Bulk pod cleanup (completed/failed) | ✗ | partial *(binary "Sanitize"; unverified)* | ✓ `:sanitize` (dry run) | |
| Apply local manifests (`:dir`) | ✗ | ✓ *(binary symbol)* | ✗ | |

### Explain / diagnosis

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| "Why is it broken" view | ✓ `X` (pods, workloads, jobs, PVCs, nodes, Argo apps and Rollouts) | ✗ | ✓ `X` | |
| Depth: scheduling in numbers, probe target, exit-code meaning, init waits, last output | ✓ | — | partial (reasons, probes, events) | See "leads" |
| Auto-refresh of explain | partial (`r`) | — | ✓ (`R` toggles 5 s refresh) | |
| Cluster linter | ✗ | ✗ (Popeye is gone from the 0.51 binary; README still mentions it) | ✗ | |
| Image vulnerability scan | ✗ | ✓ *(binary: ImageScan, grype)* | ✗ | |
| Runtime diagnostics (`:info`, latency per request class) | partial (`:config`, log file) | partial (`k9s info`: paths only) | ✓ | |

### Events / timeline

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Events per object, newest first | ✓ `E` | ✓ | ✓ (by UID) | |
| Session timeline of observed state changes | ✗ (planned M21) | ✗ | ✓ `T` | |
| Watch notifications (bell, desktop) | ✗ | ✗ | ✓ `:notify` | "Tell me when the canary finishes" |
| Action journal (what I changed) | ✗ | ✗ | ✓ `:journal` (optionally to a file) | |

### Relationships

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Xray tree | ✗ (planned M17) | ✓ `:xray` | ✓ `:xray` | |
| Used-by (ConfigMap/Secret/PVC/SA → pods) | ✗ | ✓ `u` | ✓ (adjacent) | |
| One hop in every direction (adjacent) | ✗ | ✗ | ✓ `u` (+ CRD children discovery) | |
| Argo app → managed resources | ✓ | ✗ (jumps config only) | ✓ (+ expand two levels) | |
| Any object → the Argo app that manages it | ✗ | ✗ | ✓ (tracking-id / instance label) | |

### Metrics & right-sizing

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| CPU/MEM pods, %CPU/%MEM nodes | ✓ | ✓ (+ % of request and limit) | ✓ (+ % of request and limit per container, QoS) | |
| Threshold colouring (configurable) | ✗ | partial | ✓ | |
| Pulses / cluster dashboard | ✓ `:pulses` (`:pulse`) | ✓ `:pulses` | ✓ `:pulse` | |
| Trend sparklines | ✗ | ✗ | ✓ (container, node) | |
| Right-sizing from Prometheus | ✗ | partial (krr plugin) | ✓ `:rightsize` (patch preview only) | |
| GPU columns | ✗ | ✓ | ✗ | |

### RBAC (can-i)

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| "What can I do here" / can-i | ✗ | partial (`:rbac`/policy views per subject) | ✓ `:can-i` (rules review + single check) | Read-only prod users |
| Hide kinds you can't list | ✗ | ✗ | ✓ | |
| Forbidden shown clearly | ✓ (`[no access]` + reason) | partial | ✓ | |

### GitOps (Argo CD / Flux)

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Applications table (sync, health, revision, auto-sync, last sync) | ✓ | ✗ (generic CRD) | ✓ (generic, + `:argocd` view) | |
| App explain down to the failing pod | ✓ | ✗ | ✓ (searches for a cause when status names none) | |
| App-of-apps children health | ✓ | ✗ | partial (children are managed resources) | |
| Deploy history + compare/commit links | ✓ `h` | ✗ | ✗ | |
| Field-level drift, ignoring defaults and ignoreDifferences | ✓ `D` | ✗ | partial (unified `:diff` vs last-applied, or vs the last watched revision) | |
| Refresh / hard refresh / sync / terminate | ✓ | ✗ (argocd plugin) | partial (sync; no refresh, no terminate) | |
| Suspend / resume auto-sync | ✗ | ✗ | ✓ (stashes the policy, restores it exactly) | Write |
| ApplicationSets (generators, produced apps) | ✗ (generic CRD) | ✗ | ✓ | |
| Remote destination → kubeconfig context hop | ✗ (says which cluster) | ✗ | ✓ (EKS ARN tail matching) | Work EKS + hub Argo |
| "Managed by X, will be reverted" warning before a change | ✗ | ✗ | ✓ | |
| Flux (Kustomization, HelmRelease, sources) | ✗ | ✗ (plugin) | ✓ | |

### Rollouts

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Rollouts table + pods | ✓ | ✗ (generic CRD) | ✗ (generic CRD) | |
| Step / weight progress inline (also in the app's resources) | ✓ | ✗ | ✗ | |
| Explain (paused step, failed analysis metric + job output) | ✓ | ✗ | ✗ | |
| Promote / full promote / abort / retry | ✓ (re-read, version-checked) | partial (plugin shells out to `kubectl-argo-rollouts`) | ✗ | |
| Revision history (stable/canary/preview) | ✓ `h` | ✗ | ✗ | |
| Restart / set image on a Rollout | ✗ | partial (plugin) | ✗ | |

### Helm

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Releases + history, no `helm` binary | ✓ | ✓ *(binary symbols)* | ✓ | |
| Values / manifest / notes | ✗ (on purpose: values may hold secrets) | ✓ (values) | ✓ | |
| Rollback / uninstall | ✗ (`c` copies the revision) | ✓ | ✓ (shells out to `helm`) | |

### History / drift

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Workload revisions with images | ✓ (Deploy, STS, DS, Rollout) | partial (`z` ReplicaSets of a Deployment) | ✗ | |
| Explain says "last change, and before" | ✓ | ✗ | ✗ | |
| Diff without last-applied (server-side apply) | ✗ ("nothing to compare") | ✗ | ✓ (vs the previous revision the watch saw) | Argo `ServerSideApply=true` |

### Multi-cluster / fleet

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Context switch, per-context settings | ✓ (glob `[[context]]`) | ✓ | ✓ (per cluster and per context files) | |
| Context aliases / EKS ARN shortening | ✓ | ✗ | partial (rename context) | |
| Fleet summary across contexts | ✗ | ✗ | ✓ `:fleet` (nodes, unhealthy pods, Flux, Argo OutOfSync) | |
| Exec credential plugins, quiet, never a login | ✓ (refresh timing, opens anyway with what to run, retries by itself) | partial *(unverified: no documented handling)* | partial (connects; login handling *unverified*) | EKS + SSO |

### Config / aliases / hotkeys / plugins

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Config file, live reload | ✓ (`:config` with provenance, safe `e` edit) | partial (reactive mode) | ✓ (`:reload`) | |
| Aliases with args | ✓ | ✓ | ✓ | |
| Hotkeys | ✗ (planned M21) | ✓ | ✓ (bookmarks on chords) | |
| Plugins | ✗ (planned M21) | ✓ (~45 community plugins) | ✓ (+ reviewed, checksummed catalog) | |
| Remappable keys | ✗ | partial (plugin override) | ✓ `[keys]` | |

### Skins / UX

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Skins | partial (auto/dark/light/high-contrast) | ✓ (any skin file, invert) | ✓ (11 palettes, hex overrides) | |
| Mouse | ✗ | ✓ (opt-in) | ✓ (opt-in, `:mouse`) | |
| Compact / fullscreen | ✓ `ctrl-e`, `F` | ✓ | ✓ | |
| Key grid that follows the row; searchable help | ✓ | partial | ✓ | |
| In-app what's new, update check | ✓ | partial (update check) | ✗ | |
| Terminal title | ✓ | ✗ | ✓ | |

### CLI / headless

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Explain from the CLI (exit codes for CI) | ✓ `k9s-rs explain` (`--all`) | ✗ | ✗ | |
| Connectivity check | ✗ | ✗ | ✓ `--check` | Verifies the EKS token chain |
| One-frame snapshot / table capture | ✗ | partial (`ctrl-s` saves the table, screen dumps) | ✓ (`--snapshot`, `:snapshot` text/json/yaml) | |
| Redacted incident bundle | ✗ | ✗ | ✓ `:bundle` (Markdown) | |
| Completions | ✓ | ✓ | ✓ (+ cluster-aware) | |

### Security

| Feature | k9s-rs | k9s | sofka | Note |
|---|---|---|---|---|
| Secrets masked by default (YAML, last-applied, describe) | ✓ (decode asks first) | partial (`x` decodes, no confirm) | partial (`x` decodes) | |
| `--readonly`, per-context read-only | ✓ (client refuses too) | ✓ | ✓ | |
| Guardrails (deny, type-name) | ✓ | ✗ | ✓ (+ `max_bulk`, type-context-name) | |
| Bulk limit | ✗ | ✗ | ✓ | |
| No kubectl dependency for shell/edit/describe | ✓ | ✗ | ✗ | |

### Performance (docs/benchmarks/2026-12-11b, 1533 pods, medians)

| Metric | k9s-rs | k9s | sofka |
|---|---|---|---|
| Startup to ready | 119 ms | 802 ms | 124 ms |
| RSS | 46 MiB | 160 MiB | 64 MiB |
| Idle CPU | 0.2 % | 5.1 % | 0.2 % |
| Filter apply / clear | 15 / 10 ms | 117 / 67 ms | 29 / 27 ms |
| Open StatefulSets | 19 ms | 393 ms | 42 ms |

---

## 2. Where k9s-rs leads

1. **Argo Rollouts, natively.** Neither k9s nor sofka 0.28.6 knows about Rollouts. sofka's binary has no `rollouts.argoproj` string, and k9s has only a plugin that shells out to `kubectl-argo-rollouts`. k9s-rs has:
   - a table with step and weight;
   - live progress inline in the Argo CD app's resources;
   - explain for a paused step and for a failed analysis metric with its job output;
   - promote, full promote, abort and retry, each re-read and version-checked;
   - a revision history with the stable, canary and preview revisions.
2. **Argo CD history and drift.** Only k9s-rs has deploy history with GitHub/GitLab compare and commit links. Its `D` drift is field-level: it compares only fields Argo set, ignores defaulting and quantity forms, and honours `ignoreDifferences`. sofka's `:diff` is a raw unified diff. k9s has neither. App explain notes the last deploy and the one before it, and app-of-apps children health is included.
3. **Exec credential plugins.** The plugin runs quietly with a timed refresh (and refreshes after sleep). k9s-rs never logs in: a failing plugin doesn't stop the TUI, the header says `✗ can't connect`, an error line says what to run (`aws sso login --profile P` for an SSO profile), the plugin is retried quietly every 10 s, and it connects by itself once that works. A failed refresh isn't retried on every request. This is the EKS + SSO day at work. Neither other tool documents anything comparable.
4. **Explain depth, and in CLI form.** Explain gives:
   - scheduling failures in numbers (largest node's allocatable, taints, missing nodeSelector labels);
   - what a failing probe checks, and "nothing listens on that port";
   - exit 137/143 meanings;
   - long-running init containers;
   - the last output of a crashed run.

   `k9s-rs explain … --all` exits 0, 1 or 2, so it works in scripts and CI. sofka's explain is TUI-only (bundle aside). k9s has no explain.
5. **Workload history.** `h` on a Deployment, StatefulSet, DaemonSet or Rollout shows its revisions with images, and explain says "last change: revision 5 (img), 12m ago; before: …".
6. **Speed and footprint.** In the benchmark above, k9s-rs is fastest at filtering and opening views, and uses the least memory. Startup ties sofka, and both are about 7× faster than k9s.
7. **Safety ergonomics.** Secrets are masked everywhere (including last-applied), and decoding asks first. Read-only is enforced in the client, not just by hiding keys. Guardrails cover Argo and Rollout verbs. `:config` shows where each setting comes from and edits the file atomically. Shell, edit, describe and port-forward are all native, with no kubectl on PATH. sofka matches k9s-rs on guardrails (and adds `max_bulk`, `:can-i` and `:journal`), so this is not a lead over sofka on every axis.
8. **Resilient streams.** Logs resume with `— reconnected —` and say when a container is waiting to restart. Port-forwards survive half-closes and show per-forward errors. Stale tables dim and say `⟳ reconnecting`.

---

## 3. Gaps worth closing

The ranking is for a user who runs Argo CD (app-of-apps) and Argo Rollouts at home, and EKS clusters with exec credential plugins at work, read-only on prod.

| # | Gap | Who has it | Why it matters for this user | Size | Risk |
|---|---|---|---|---|---|
| 1 | **"Managed by Argo app X" everywhere.** Reverse-lookup any object to its Application (tracking-id annotation, else instance label), show it in describe/explain, `enter` to the app. Warn before edit/delete/scale/restart that self-heal will revert or recreate it. | sofka | Every object in both of your clusters is Argo-managed. Today you can go from app to object but not back, and an edit at home gets silently reverted. | S–M | Read-only lookup. The warning only adds caution. |
| 2 | **Workload-level logs.** `l` on a Deployment, Rollout, StatefulSet, Service or marked pods, merged by time with a pod prefix. For a Rollout, tag lines canary/stable. | k9s, sofka | Watching a canary means comparing the new and old pods' logs side by side. Today it is one pod at a time. | M | None (read). Bound the stream count. |
| 3 | **Relationships: used-by and xray (M17).** ConfigMap, Secret, PVC or SA → the pods using it. Service → endpoints/pods. Pod → node, claims, config. A tree for a workload. | k9s (xray, `u`), sofka (adjacent, xray) | "Who mounts this Secret, and what breaks if I rotate it?" on read-only prod. You can't answer it in the TUI today. | M | Read only. Lists can be large: cap them and say when the result is incomplete. |
| 4 | **"What just changed".** Keep the previous watched revision of changed objects, then `:diff` against it when there is no last-applied record (server-side apply, Helm, controllers). Optionally add a session timeline (M21). | sofka | k9s-rs drift says "nothing to compare" for Argo apps with `ServerSideApply=true` and for objects that Rollouts or HPA change. Seeing a Rollout's spec flip during a promote is a common question. | M | Memory: bound it (sofka keeps 256 objects). Mask Secret values. |
| 5 | **`:can-i`.** A rules review for the namespace, plus a single verb/resource check. Optionally hide kinds you can't list. | sofka (k9s partial: policy views) | Read-only on prod: you need to know before trying whether you can exec, read Secrets or port-forward, and why a view says `[no access]`. | S | Read only. Rules reviews can be incomplete with webhook authorizers, so say so. |
| 6 | **Watch notify.** Mark an object and get a flash, bell or OSC 9/777 desktop notification on state transitions (Rollout step or completion, app Synced/Healthy, pod Ready). | sofka | "Tell me when the canary reaches 100 % / the app is Healthy" while you do something else. This fits Rollouts and Argo exactly. | S–M | None. Stop notifications on `:ctx`. Multiplexers swallow OSC, so offer a command fallback. |
| 7 | **Cross-context, then fleet.** First `:app @ctx` and `:po @ctx ns`. Later a `:fleet` row per chosen context: reachable, k8s version, nodes ready, unhealthy pods, Argo OutOfSync/Degraded, Rollouts paused/aborted. | `@ctx`: k9s, sofka · fleet: sofka | You run several EKS contexts plus home. Today a glance across them is N `:ctx` switches, each running a credential plugin. | `@ctx` S · fleet M–L | A fleet runs N credential plugins at once and must never prompt (quiet mode, per-context timeout). It is read only. |
| 8 | **Wide columns (M16) and per-kind extra columns.** At least `ctrl-w` (`-o wide`). Later, user-chosen JSONPath columns (for example image tag, the Argo instance label). | k9s, sofka | Node, IP and image are often what you came for. It is cheap. | S (wide) · M (custom) | None. |
| 9 | **ApplicationSets and remote destinations.** An ApplicationSet table (generators, produced apps, errors). For an app whose destination is another cluster, `enter` on a resource finds the kubeconfig context serving that server/name (EKS ARN tail) and hops there. | sofka | App-of-apps setups often grow into ApplicationSets. A hub Argo CD managing EKS clusters is common at work. | M | The hop runs that context's credential plugin. It is read only. |
| 10 | **Hotkeys + plugins (M21).** Hotkeys are S. Plugins add scopes, placeholders, background/terminal modes, `confirm`, and `readonly_ok`, and must pass guardrails. | k9s, sofka | Escape hatch for `kubectl argo rollouts dashboard`, `aws eks …`, `stern`, `krr`. | M | Arbitrary commands: refuse in read-only unless marked safe. Never pass Secrets. |
| 11 | **Attach (M16) and an ephemeral debug container.** A debug container is offered when `sh` is missing (distroless), prefilled image, `--target` process namespace. | k9s (attach; debug via plugin), sofka | Distroless images at home. On read-only prod it is refused, which is still the right answer. | Attach S · debug M | Debug is a write (an ephemeral container can't be removed). Add a guardrail action `debug` and confirm with the image named. |
| 12 | **Headless `k9s-rs check`.** Connect (running the credential plugin), discovery, version, can-list-pods, and whether watches establish. Exit codes. | sofka (`--check`, `info`) | "Is my SSO/EKS chain OK" in a script or a fresh shell without opening the TUI. | S | Read only. |
| 13 | **Argo CD: suspend/resume auto-sync.** Remove `automated` and stash the exact policy, restore it on resume. Pair it with gap 1's warning ("suspend self-heal first?"). | sofka | At home: debug a live object without self-heal fighting you, then restore it exactly. | S–M | Write. If the stash is lost, auto-sync stays off. Add guardrail actions `suspend` and `resume`, and refuse in read-only. |
| 14 | **Redacted incident bundle.** YAML (Secrets masked), owner, explain, events, last logs, written as one Markdown file. `k9s-rs explain` already covers half of it. | sofka | Pasting a prod incident into a ticket or chat safely. | S–M | Redaction must be conservative (env from Secrets, credential-like annotations). |
| 15 | **Global `:find`.** Fuzzy object names across common kinds and all namespaces, with an "incomplete" note when RBAC blocks a kind. | sofka | "Where is that thing called payments-…" across a big EKS cluster. | S–M | Many list calls: cap them, and use the cache. |
| 16 | **Small UX:** save logs (`ctrl-s`), copy any cell, sort by any column, saved port-forwards, threshold colours, mouse (opt-in). | k9s / sofka | Each one is minor, but together they come up daily. | S each | None, except saved forwards, which must stay on 127.0.0.1. |
| 17 | **Rollout restart.** Set `spec.restartAt`, as `kubectl argo rollouts restart` does. | ✗ (k9s plugin) | Completes the Rollout verbs: `r` on a Rollout is retry today, so use another key. | S | Write: confirm, guardrail `restart`. |

**Top 8 in order:** 1 Argo reverse-lookup + revert warning · 2 workload/Rollout logs · 3 used-by/xray · 4 diff vs last watched revision · 5 `:can-i` · 6 notify · 7 `@ctx` then fleet · 8 wide columns.

### Gaps not worth it (and why)

- **Flux**: you don't run it, and sofka owns that niche. Revisit if users ask.
- **Helm values, manifest, rollback and uninstall**: values often hold credentials. k9s-rs deliberately never decodes them, and this is a selling point. With Argo CD, Helm charts are rendered by Argo and there are no Helm releases to roll back. *Maybe* a manifest view with Secret objects masked, later.
- **Set image**: on GitOps clusters it is reverted by self-heal. It would teach the wrong habit.
- **Node shell / node debug pods**: privileged host access. You are read-only on prod and run kind or k3s at home. The risk and the support cost outweigh the value.
- **PVC browser with helper pods and uploads, and file transfer**: writes, plus exec quoting pitfalls (sofka's docs list many edge cases). A read-only "browse through a pod that already mounts it" is the most worth keeping from M16.
- **Right-sizing from Prometheus, VictoriaLogs, trend sparklines**: each needs a backend you would have to run and configure. This is large for little day-to-day value. Plugins (gap 10) can call `krr`.
- **HTTP benchmarks (`hey`)**: niche. Use a real load tool.
- **Image vulnerability scans**: large, needs a CVE database, and other tools do it better.
- **Popeye**: gone from k9s 0.51 itself.
- **Plugin catalog / registry with checksums**: a supply-chain and maintenance burden. Local plugins (gap 10) are enough.
- **Workspaces, bookmarks, resource cycling, remappable keys**: aliases and hotkeys cover most of it. Remapping adds a large testing surface.
- **Pod "sanitize" bulk cleanup, `:dir` apply**: writes that GitOps or controllers should own.
- **GPU columns, skin catalog/hex overrides**: low value for this user. High-contrast and auto already cover accessibility.
- **Reading k9s config formats**: excluded by the clean-room rule (PLAN §1).

---

## 4. Sources

**k9s-rs (local, at `6d45bb0`):**
- `/Users/charalamposlamprou/Repos/k9s-rs/README.md` (full)
- `/Users/charalamposlamprou/Repos/k9s-rs/docs/PLAN.md` (Status, §1, M13–M24)
- `/Users/charalamposlamprou/Repos/k9s-rs/CHANGELOG.md` (v0.30–v0.39.1)
- `/Users/charalamposlamprou/Repos/k9s-rs/docs/benchmarks/2026-12-11b-k9s-rs-vs-k9s-vs-sofka.md`

**k9s 0.51.0:**
- `k9s version -s`, `k9s help`, `k9s info` (local, offline).
- `strings /opt/homebrew/bin/k9s` for view symbols: `internal/view.(*Xray|*Pulse|*HelmChart|*Workload|*Dir|*ImageScan|*Policy|*Rbac)`, and the strings "Set Image", "Sanitize", "Transfer". There is no `popeye` string, so Popeye is treated as removed (inferred, *unverified* against the release notes).
- https://github.com/derailed/k9s/blob/v0.51.0/README.md (key bindings, config, node shell, FastForwards, custom views, jumps, plugins, benchmarks, RBAC).
- `gh api repos/derailed/k9s/contents/plugins?ref=v0.51.0` (community plugin list: argocd, argo-rollouts, flux, debug-container, log-jq, resource-recommendations, …).
- https://k9scli.io/topics/commands/, /topics/config/, /topics/plugins/, /topics/hotkeys/, /topics/aliases/, /topics/skins/, /topics/columns/.
- **Unverified:** https://k9scli.io/topics/xray/, /topics/pulses/, /topics/popeye/ and /topics/benchmarks/ return 404 today. Those cells come from the README and binary symbols. Other k9s cells marked *unverified*: workload-level logs in 0.51, handling of exec credential plugins, and where "Sanitize" applies.

**sofka 0.28.6:**
- `sofka --version`, `sofka --help`, `sofka info --offline` (local).
- `strings /opt/homebrew/bin/sofka`, searched with a small Python context script (the palette list, module paths `src/app/{adjacent,authz,bundle,gitops,argocd,rightsize,notify}.rs`, journal). There is no `rollouts.argoproj` or `promote` string, so there is no Argo Rollouts support.
- https://github.com/nklmilojevic/sofka, read at tag `v0.28.6` (`a973599`): `README.md`, `docs/features.md`, `docs/vs-k9s.md`, `docs/safety.md`, `docs/debugging.md`, `docs/providers.md`, `docs/keys.md`, plus `docs/views.md`, `plugins.md`, `keybindings.md`, `configuration.md` and `filtering.md` (fetched, skimmed). Fetched with `gh api repos/nklmilojevic/sofka/contents/docs/<f>?ref=v0.28.6 -H "Accept: application/vnd.github.raw"`.
- **Unverified:** sofka's behaviour when an exec credential plugin needs an interactive login, since the docs only say it connects with exec plugins. Also, upstream is at v0.44.1, so features added after 0.28.6 are not reflected here.
