# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.8.42] - 2026-12-30

### Fixed
- The namespaces on the keys `1`-`9` are ones the cluster has: a name typed
  wrong gets no key and isn't remembered, and those saved earlier or deleted
  since go away. Opening one that doesn't exist says so, and the next start is in
  the last one used that does.

## [0.8.41] - 2026-12-27

### Changed
- Read-only (`--readonly`, or a context's `readonly`) holds in the connection to
  the cluster too: whatever the app asks for, only reads, port-forwards and access
  reviews go through. Shells are refused there as well.

### Fixed
- When switching to a context fails, k9s-rs no longer shows or changes the
  cluster it left under the other one's name.

## [0.8.40] - 2026-12-27

### Added
- `:ctx` lists clusters that have a user of the same name but no context, and
  they connect like one.
- `ctrl-d` in `:ctx` deletes a context from the kubeconfig, with its cluster and
  user when nothing else uses them. It asks first and keeps a copy of the file.

### Changed
- `:ctx` reads the kubeconfig each time it opens, so a context added since shows
  without a restart, with the config's rules for it.

## [0.8.39] - 2026-12-27

### Added
- When a cluster stops answering and the kubeconfig names another address for
  it, as after making a kind cluster again, k9s-rs reconnects by itself and keeps
  the views.

## [0.8.38] - 2026-12-27

### Added
- A CRD added while k9s-rs runs can be opened within a few seconds, without a
  restart. Without the right to watch CRDs, a name k9s-rs doesn't know makes it
  ask the cluster again.

## [0.8.37] - 2026-12-27

### Added
- `h` on an Argo Rollout shows its revisions, with their images and pods, and
  which is `stable`, `canary` or `old` (`active` or `preview` for blue-green).

## [0.8.36] - 2026-12-27

### Added
- `ctrl-l` on an older revision of a Helm release rolls the release back to it.
  The dialog says how the chart, the values and the objects change, never a
  value. It runs `helm`, which has to be installed.

## [0.8.35] - 2026-12-27

### Fixed
- `b` on a PVC works in a namespace that enforces the "restricted" Pod Security
  standard: refused as root, the helper pod runs as nobody without privileges.

## [0.8.34] - 2026-12-27

### Added
- `l` on a Deployment, StatefulSet, DaemonSet, ReplicaSet, Job, Rollout or
  Service shows the logs of all its pods in one view, each line marked with its
  pod, and in a Rollout with `stable` or `canary`. `c` goes through the roles and
  the pods. Pods join and leave while it is open. Also from an Argo CD app's
  resources and from Xray.

### Fixed
- The logs of a pod being deleted no longer say its container is waiting for a
  restart.

## [0.8.33] - 2026-12-27

### Fixed
- Long lines wrap in explain, YAML, Helm documents, diffs, the config and the
  release notes, as they did in describe. They were cut at the window's edge,
  with no way to see the rest.

## [0.8.32] - 2026-12-27

### Fixed
- Resources that exist only in an older or newer version of their API group than
  the one the cluster prefers can be opened, such as Prometheus's
  `scrapeconfigs`, `alertmanagerconfigs` and `prometheusagents` (`v1alpha1`).

## [0.8.31] - 2026-12-27

### Fixed
- The view's own section at the top of `?` left out the number keys. It now names
  every namespace on `0` to `9`, of which the header has room for `0` to `6`, and
  a log's time windows.

## [0.8.30] - 2026-12-27

### Added
- `?` starts with every key of the view it was opened on.

### Changed
- The header names every key that acts on a view, in as many columns as fit, the
  ones for its kind first. `enter`, `e`, `c`, `J`, a pod's `p` and `shift-f`, a
  Deployment's `ctrl-l` and most log keys were missing.
- In logs the header shows what `0` to `5` do: the tail, or the last 1m to 6h.

### Fixed
- The header no longer names keys that do nothing on a view, such as the
  namespaces and `ctrl-z` in a describe.
- A crash on `l` in Xray, on a pod listed without its containers (a secret's or
  config map's tree).

## [0.8.29] - 2026-12-27

### Added
- `x` in a secret's describe shows its values, after asking; before, only the
  YAML could show them.

### Fixed
- The header names the `x` key on a secret and in Helm documents; it was cut off
  for lack of room.

## [0.8.28] - 2026-12-27

### Changed
- A secret's YAML masks its values (`••••`) instead of showing them
  base64-encoded, which anyone can decode.
- `x` asks before it shows the values of a secret or a Helm document; `x` again
  masks them at once.

### Fixed
- A crash when a text with a `/` search active was read again and came back
  shorter, such as a secret going from decoded to encoded.

## [0.8.27] - 2026-12-27

### Fixed
- `esc` after a command for the view already open no longer reopens that view,
  even when the cluster's kinds changed since it was opened.
- `esc` back to a cluster-wide table such as nodes brings back the namespace you
  were in, so the next `:po` opens there.

## [0.8.26] - 2026-12-27

### Fixed
- `esc` did nothing after a `:` command. It now goes back to the view the
  command replaced, with its namespace, filter and selector, one view at a time.

## [0.8.25] - 2026-12-27

### Changed
- The `:` prompt's list has a header, each kind's group and version, and how
  many there are in the current namespace. The count comes from an open table,
  or from the server a moment after typing: one small request per kind that
  reads no object's content, kept for 30 s. Under the list are its keys.

## [0.8.24] - 2026-12-27

### Added
- The keys to know on each view, at the right of the bottom line; the fault
  count and the filter and mark keys under a table that leaves room.
- `d`, `y`, `X` and, on a pod, `l` work in describe, YAML and explain: they open
  the same object's other views.

## [0.8.23] - 2026-12-27

### Changed
- `:xray apps` shows the Argo CD apps of every namespace: they live in Argo
  CD's own, so it was empty from anywhere else. `:xray apps <ns>` still picks
  one.
- An Xray with nothing to show says so, and how to look everywhere.

## [0.8.22] - 2026-12-27

### Changed
- Describe of every other kind has the pods' layout: what the object is and how
  it does, its conditions and events beside it on a wide screen. Workloads show
  their replicas, strategy, selector and containers; Jobs and CronJobs their
  progress and schedule; Services and Ingresses their addresses, ports and
  rules; nodes their versions, resources and taints; a claim its storage. Any
  other object, CRDs included, shows its status first, then every other field.
- A condition is coloured by what it means: `DiskPressure False` is good.

### Fixed
- Describe left out fields outside `spec`, `data` and `status`, such as a
  Role's rules or a StorageClass's provisioner.

## [0.8.21] - 2026-12-27

### Changed
- Describe of a pod shows what matters first: node, status and IP, then each
  container with its state, last exit, restarts, requests, limits and
  environment in one place, then conditions, volumes and events, the newest
  first. From 143 columns on, the last three are beside the containers; long
  lines wrap instead of being cut. Fields left out, such as tolerations and
  probes, are in the YAML (`y`). Other kinds are described as before.

## [0.8.20] - 2026-12-27

### Added
- Xray covers Argo Rollouts and Argo CD apps (`x` on a row, `:xray rollouts`,
  `:xray apps`). A Rollout shows its stable and canary (or active and preview)
  ReplicaSets with the Services pointed at each; an app shows what it manages,
  each workload with its own tree. Going up from a Secret, ConfigMap, claim or
  ServiceAccount finds Rollouts too.

### Fixed
- `:xray <kind> all` linked objects of different namespaces when their labels
  or names matched, such as a Service with another namespace's pods.

## [0.8.19] - 2026-12-27

### Changed
- `enter` in Xray opens what it does in the object's own table: a workload's or
  Service's pods, a pod's containers, and the YAML of anything else. `d` still
  describes, and the header says what `enter` opens on each line.

## [0.8.18] - 2026-12-27

### Fixed
- `enter` on a container in Xray opens its logs; it did nothing.

## [0.8.17] - 2026-12-27

### Changed
- The header shows a view's keys past the sixth in a second column where the
  terminal is wide enough, ahead of the logo: on pods, Kill, Explain, Xray and
  Mark.

## [0.8.16] - 2026-12-27

### Changed
- `:helm`, a release's revisions and Xray update by themselves when something
  changes, keeping the cursor, scroll, sort, filter and marks. When the server
  can't be read, what was shown stays, marked as not current.
- Helm records already read aren't read again: only new ones are, so a refresh
  costs little on clusters with many releases.
- `r` in Xray reads again without blanking the tree, and works in `:helm`.

## [0.8.15] - 2026-12-27

### Added
- The config file applies while k9s-rs runs: guardrails, read-only contexts,
  aliases, skins and context sections, within a second or so of saving. A file
  with an error leaves the old settings in place and says what is wrong;
  `:config` shows when it was reloaded. `--readonly` always holds.

### Fixed
- `:config` said `readonly false` for a context section with `readonly = false`
  under a top-level `readonly = true`, which was (and is) read-only.
- `s` in a pod's container list went past `shell` guardrails; they apply there
  too.

## [0.8.14] - 2026-12-27

### Added
- Pulses names the busiest node by CPU and by memory (`no metrics-server`
  without metrics), and has tiles for Argo CD apps and Rollouts on clusters
  that have them. In a namespace, the apps are those that deploy into it.

### Changed
- Pulses folds repeated warnings into one line per reason and object, with the
  count and the newest message, and drops them once they are an hour old.
- Pulses at 80×24 puts the tiles side by side, leaving room for more warnings.

### Fixed
- `enter` on a Pulses warning opened an empty table: a filter such as `^web$`
  now matches a whole name in every table.

## [0.8.13] - 2026-12-27

### Added
- Guardrail action `port-forward`, to refuse port-forwards or want the pod's
  or service's name typed.

### Changed
- A `confirm = "type-name"` guardrail on `scale` now wants the object's name
  typed after the count, where it only showed its reason.

## [0.8.12] - 2026-12-27

### Changed
- `r` on a Rollout among an Argo CD app's resources retries it (asking first,
  guardrail `retry`), as in the Rollouts table; on the other rows it still
  reads the list again.

### Fixed
- `p`, `ctrl-p` and `a` on a Rollout of an app deployed to another cluster no
  longer act on a rollout of the same name in this one.

## [0.8.11] - 2026-12-26

### Added
- A newer release shows in the header (`0.8.10 → 0.9.0`) and in `:config`,
  checked once a day in the background (`update_check = false` or
  `K9SRS_NO_UPDATE_CHECK` turn it off).

## [0.8.10] - 2026-12-26

### Added
- Credential plugins never prompt (`interactiveMode: Never` in memory). When
  one fails, k9s-rs stays on the context, says what to run (`run aws sso
  login --profile P` for an expired SSO login) and connects by itself once it
  works.

### Fixed
- A failed plugin's output no longer reaches the log or the screen.

## [0.8.9] - 2026-12-26

### Added
- `[[guardrail]]` config rules refuse changes (`deny = true`) or want the
  object's name typed (`confirm = "type-name"`) by context, namespace,
  resource and action.

## [0.8.8] - 2026-12-26

### Added
- Named skins (`classic`, `dark`, `light`, `high-contrast`): `skin = "name"`
  at the top level or in a `[[context]]` section, `[skin]` colours over a
  `base`, and `:skin [name]` to switch.

## [0.8.7] - 2026-12-26

### Added
- `[[context]]` config sections, matched by glob on the context's name; the
  first section that sets a key wins. A context's `alias` (else a short name
  for EKS, GKE and kind contexts) is shown in the header and `:ctx`.

### Fixed
- The README's Config heading, lost in an earlier edit.

## [0.8.6] - 2026-12-26

### Added
- Objects an Argo CD app manages say so: a note in their explain, a line
  in delete, scale, restart and rollback confirmations, and a comment on
  top in the editor.

## [0.8.5] - 2026-12-26

### Added
- Argo CD app actions: `r` refresh, `R` hard refresh, `s` sync, `t`
  terminate. Argo Rollout actions: `p` promote, `ctrl-p` full promote, `a`
  abort, `r` retry. Each asks first and is refused when it doesn't apply.

## [0.8.4] - 2026-12-26

### Added
- `X` explains Argo CD apps (failed syncs, out-of-sync and drifted
  resources, degraded ones down to the pod) and Argo Rollouts (paused step,
  aborted analysis).

## [0.8.3] - 2026-12-26

### Added
- `D` (or `:diff`) on an Argo CD app's resource shows what changed outside
  git, against the record Argo CD's apply left.

## [0.8.2] - 2026-12-26

### Added
- `h` on an Argo CD app lists what it deployed; `c` and `C` copy the
  compare and commit links.

## [0.8.1] - 2026-12-26

### Added
- `enter` on an Argo CD app lists the resources it manages, a Rollout's
  progress included, and opens, describes or explains them.

## [0.8.0] - 2026-12-26

### Added
- `:applications` lists Argo CD Applications and `:rollouts` Argo Rollouts,
  with their own columns and colours; `enter` on a Rollout shows its pods.
- `scripts/dev-argo.sh` adds Argo CRDs and objects to the dev cluster.

### Fixed
- A first view named by a kind the cached discovery didn't know yet (a CRD
  added since) opens once discovery is fresh, instead of staying on pods.

## [0.7.4] - 2026-12-26

### Added
- Pulses has a headline, the cluster's CPU and memory, a CronJobs tile,
  per-kind breakdowns, and keys: move across the tiles, `enter` opens a
  tile's kind (faults only when it has problems) or a warning's object,
  `r` reads again.

## [0.7.3] - 2026-12-26

### Added
- `:config` shows the settings in effect and where each comes from; `e`
  edits the file.
- `:whatsnew` shows what changed in each version; after an upgrade a
  one-time notice points at it.
- Commands are suggested as you type `:`, and a command typed in full is
  never replaced by a kind it is a prefix of (`:config` vs configmaps).

## [0.7.2] - 2026-12-26

### Added
- `:can-i` shows what you may do with the kind on top; `:can-i <verb>
  <resource> [ns|all]` answers one question.

## [0.7.1] - 2026-12-26

### Added
- `D` in a Helm release's revisions compares two revisions: values by path,
  then the manifest by object, secrets masked.

## [0.7.0] - 2026-12-26

### Added
- `:helm` lists Helm releases and their revisions from Helm's own records,
  with each revision's manifest, notes and values, secrets masked.

## [0.6.0] - 2026-12-26

### Added
- `x` (and `:xray <kind> [ns|all]`) shows how objects relate as a tree: down
  from workloads, pods and services to what their containers use, up from
  secrets, config maps, claims and service accounts to who uses them.

## [0.5.1] - 2026-12-26

### Added
- `h` on a deployment, statefulset or daemonset lists its revisions with
  their images; `c` copies a revision's images.

## [0.5.0] - 2026-12-26

### Added
- `X` explains what is wrong with an object, worst first, with the recent
  warning events as evidence; `k9s-rs explain` prints the same report and
  exits 0, 1 or 2.

## [0.4.29] - 2026-12-26

### Added
- `b` on a pvc browses it: a busybox helper pod mounts it read-only at
  `/data`, a shell opens there, and the pod is deleted afterwards. The dev
  cluster has an `uploads` claim.

### Fixed
- The flash after a long shell or edit no longer vanishes at once (the
  missed clock ticks fired in a burst).

## [0.4.28] - 2026-12-26

### Added
- `shift-f` port-forwards services too, through a running pod on the
  target port (by number or name). Forwarded rows show `⇄` and the header
  shows how many forwards are open. The dev cluster has a `web` service.

### Fixed
- The help snapshot missed the `e` line (CI failed on #64).

## [0.4.27] - 2026-12-26

### Added
- `e` edits the selected object in `$KUBE_EDITOR`, `$EDITOR` or `vi`, as
  `kubectl edit` does: a refusal reopens the editor with the server's reason.

## [0.4.26] - 2026-12-26

### Added
- `ctrl-l` on a deployment rolls back to the revision before, naming it and
  its images first; a paused deployment, or a rollout landing meanwhile,
  is refused.

## [0.4.25] - 2026-12-26

### Added
- `t` on a cronjob runs it now (a Job from its template, owned by it).
  The dev cluster has a cron job to try it on.

## [0.4.24] - 2026-12-26

### Fixed
- A release no longer fails when the previous release's Homebrew formula
  lands on main while it runs.

### Added
- On nodes: `u` cordons or uncordons, `r` drains (cordon, evict all but
  DaemonSet and static pods, delete finished ones), each after asking.

## [0.4.23] - 2026-12-26

### Added
- `ctrl-k` kills pods: delete with a grace period of 0, after the same
  confirmation as delete.

## [0.4.22] - 2026-12-26

### Added
- `l` on a pod with several containers shows all of them in one view: each
  line starts with its container's name, earlier lines merged in time
  order, `/` matches the name too; `c` cycles all → one → the next.

## [0.4.21] - 2026-12-26

### Added
- Logs mark gaps: `— reconnected —` where a dropped stream resumed, and
  `— container exited (Error, code 1); waiting for restart —` once while a
  container is down.

## [0.4.20] - 2026-12-26

### Added
- Logs: `J` shows JSON lines as `LEVEL message key=value`, the level
  coloured; filters still match the raw line.

## [0.4.19] - 2026-12-26

### Added
- Logs: `1`–`5` show only the last 1m, 5m, 15m, 1h or 6h; `0` the tail
  again.

## [0.4.18] - 2026-12-26

### Added
- Logs: `/text` keeps the matching lines and `!` only warnings and errors
  (a JSON line's `"level"` counts); both follow new lines.

## [0.4.17] - 2026-12-26

### Added
- Deployments, stateful sets and daemon sets have a STATUS column beside
  READY (`Ready`, `Progressing`, `Unavailable`, `ScaledDown`) that colours
  the row; a pod that restarted in the last 10 minutes turns amber.

## [0.4.16] - 2026-12-26

### Added
- Discovery is cached per context, so the first view (CRDs included)
  opens before discovery answers.

## [0.4.15] - 2026-12-26

### Added
- A server that stops answering is noticed (a check every 10 s): tables
  keep their rows dimmed, say `⟳ reconnecting <age>`, the header says
  `✗ unreachable`, and every watch restarts when it answers again. A refused
  watch says `[no access]` and shows the server's reason in full.

## [0.4.14] - 2026-12-26

### Added
- `?` opens on the current view's keys (tables, documents or logs), then
  the rest; `/` searches help, describe and YAML, keeping the matching
  lines.

## [0.4.13] - 2026-12-26

### Added
- `F` shows describe, YAML, logs or events alone (`esc` or `F` restores);
  `ctrl-e` hides the header in every view.

## [0.4.12] - 2026-12-26

### Added
- `:nodes` has a PODS column: the pods scheduled on each node, counted
  from a pod watch that runs only while the table is open.

## [0.4.11] - 2026-12-26

### Added
- CPU and MEM columns for pods and nodes when metrics-server is there,
  polled every 15 s while the table is on top, kept through watch updates,
  and sorted by amount with `C` and `M`.

## [0.4.10] - 2026-12-26

### Added
- `ctrl-space` marks from the last mark to the cursor; `ctrl-\` clears the
  marks; `0`–`9` pick namespaces (nine recent ones are kept).

## [0.4.9] - 2026-12-26

### Added
- `←` / `→` scroll a table's columns sideways, NAME and NAMESPACE pinned;
  `‹` in the header says columns are scrolled away on the left.

### Fixed
- With NAME sorted, its sort arrow no longer stopped NAME being the column
  cut last.

## [0.4.8] - 2026-12-26

### Added
- `/!regex` hides the matching rows; `/-f text` matches names fuzzily.

## [0.4.7] - 2026-12-26

### Added
- `:` commands take a namespace (`all` or `-A`), a `/filter` and a label
  selector in any order (`:po shop /web app=web`); `:ctx NAME` switches
  straight away; an empty line offers the recent commands, and after a
  kind the namespaces (or contexts after `ctx`).

## [0.4.6] - 2026-12-26

### Added
- `[` / `]` step back and forward through the commands typed at `:`; `-`
  toggles to the view before the last move.

## [0.4.5] - 2026-12-26

### Added
- `J` jumps to the selected object's owner (pod to replica set to
  deployment), shown alone; `esc` comes back.

## [0.4.4] - 2026-12-26

### Added
- `enter` opens what a row holds, as in kpilot: a deployment's, stateful
  set's, daemon set's, replica set's, job's or service's pods (by its label
  selector), a node's pods in every namespace, a pod's containers (`enter`
  logs, `p` previous logs, `s` shell), a CRD's objects. `esc` comes back.

## [0.4.3] - 2026-12-26

### Added
- `k9s-rs completion zsh|bash|fish` prints a shell completion script.

## [0.4.2] - 2026-12-26

### Added
- `--kubeconfig`, `--config`, `--log-file` and `--log-level` (also
  `K9SRS_LOG`), as in kpilot.

## [0.4.1] - 2026-12-26

### Added
- `k9s-rs <resource>` opens that view first (`k9s-rs deploy -A`); a name
  that matches nothing says so and opens pods.

## [0.4.0] - 2026-12-26

### Changed
- Keys follow kpilot: `E` for an object's events (was `e`, kept free for
  edit), `p` for a pod's previous logs, `g` / `G` for first and last, and
  sorting on `N` `A` `S` `P` `C` `M` (name, age, status, namespace, CPU,
  memory) instead of any capital letter.

## [0.3.0] - 2026-12-26

### Added
- Each context's last namespace (all namespaces included) and its recent
  ones (the `1`–`5` keys) are remembered in
  `~/.local/state/k9s-rs/state.toml` and used at start and on `:ctx`, unless
  `-A`, `-n` or the config say otherwise.
- `k9s-rs ctx` starts on the contexts table, connected to nothing, the
  cursor on the current context; so does a kubeconfig with no usable current
  context, saying why. `enter` connects; until then resource commands wait,
  and a context that fails to connect leaves the picker up to try another.
- The README shows the shell installer (`curl … | sh`).

## [0.2.0] - 2026-12-26

### Added
- Delete with `ctrl-d`: the marked rows, or the selected one, after a
  confirm dialog. In a context whose name contains "prod" the name (or, for
  several, the count) must be typed. Read-only contexts never get a dialog.
- Scale with `s` on anything with a scale subresource (deployments,
  stateful sets, CRDs that have one): the current count is prefilled and
  replaced by the first digit typed.
- Rollout restart with `r` on deployments, stateful sets and daemon sets,
  typed out in production contexts like a delete.
- Copy with `c`: the selected name, the marked names, or a describe or
  YAML view's text, to the system clipboard and through OSC 52 (so it
  works over SSH and in tmux).
- Shell with `s` on a pod (a container picker when it has several): bash
  where the image has it, else sh, through the API server directly (no
  kubectl needed). The terminal size follows the window; `exit` comes back.
  Not offered in read-only contexts.
- Port-forward with `shift-f` on a pod: `local:remote`, prefilled from
  the container ports, listening on localhost only. `:pf` lists the running
  forwards and `ctrl-d` there stops one. Allowed in read-only contexts,
  since nothing in the cluster changes.
- Label filter: `/-l app=web` watches again with that label selector,
  shown in the title; `esc` clears it.
- Homebrew: `brew tap charalamposlamprou/k9s-rs https://github.com/charalamposlamprou/k9s-rs`
  then `brew install k9s-rs`; release archives for macOS and Linux.
- Pulses (`:pulses`): a tile per kind (pods, deployments, stateful sets,
  daemon sets, jobs, PVCs, nodes) with its count, a bar of health segments
  and `✓ ◐ ✗ ●` counts, and the last hour's warnings below. Live from
  watches; `0`–`5` switch namespace, `d`/`y` describe a warning. Daemon sets
  short of DESIRED now count as warnings.

## [0.1.0] - 2026-12-26

### Added
- Project scaffold: workspace, CI on Linux and macOS, file logging.
- Row health from printed STATUS, READY and TYPE columns, CRDs included.
- Live tables: sort by any column, regex filter, faults only, marks.
- Columns fit the width: hidden from the right with `›`, NAME cut last.
- Kind names resolve from plurals, singulars, short names, group-qualified
  names and config aliases.
- App state machine: `:` commands with completion, `/` filter, `ctrl-z`,
  shift+letter sort, describe and YAML views, `:ns` and `0`–`5` namespace
  switching, `:ctx` context switching, help, stale-watch tracking.
- Classic header: context block, namespace/action/global hints and logo,
  giving way in order when the terminal is narrow.
- Body box with a centred title (`Pods(shop)[12]`, `[5/12] </regex>`,
  `<faults>`, `[stale]`), health-coloured rows, a full-width cursor row,
  sort arrows, and crumbs with flash messages.
- `:` and `/` prompt box with a greyed completion, and a suggestion list
  (name, alias, kind, count).
- Connect through the kubeconfig; discovery of every kind, CRDs included;
  server version; cluster CPU and memory from metrics-server.
- Live tables from server-side Table watches (kubectl's columns for any
  kind), batched per arrival; stale watches back off and resume or relist.
  Ages are drawn from creation times, so they stay current.
- The `k9s-rs` binary: `--context`, `-n`, `-A`, `--readonly`; a terminal
  loop that draws once per batch of events and exits on quit, on SIGHUP,
  SIGTERM or SIGINT, or when the terminal goes away.
- `scripts/dev-cluster.sh`: a kind cluster with healthy and broken
  workloads (crash loop, image pull error, pending, OOMKilled, failed job,
  two-container pod, a logger).
- Describe for any kind (metadata, spec and status as aligned key/value
  pairs, then events) with aqua keys and coloured state words; YAML without
  managed fields. Secrets show sizes in describe, base64 in YAML, and decode
  only on `x`; kubectl's last-applied manifest of a secret is hidden until
  then.
- Logs (`l` on a pod): follow, wrap, timestamps, previous run, a
  container picker for pods with several; the level word coloured and
  timestamps dim. Bounded to 10,000 lines, resumed after the last
  timestamp when the stream drops, and only the lines on screen are drawn.
- Events: `:events` newest first with warnings highlighted, and `e` on any
  row for the events about that object.
- Config file `~/.config/k9s-rs/config.toml`: aliases, default namespace
  and view, namespace favourites, per-context read-only and namespace, and
  a skin of 256-colour indexes. Read-only shows on the crumbs line. A bad
  or unknown config is a warning on start, never a failure.
- The log never holds object contents or credentials: dependency logs
  that carry response bodies or headers are capped whatever `K9SRS_LOG`
  says.

[Unreleased]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.42...HEAD
[0.8.42]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.41...v0.8.42
[0.8.41]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.40...v0.8.41
[0.8.40]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.39...v0.8.40
[0.8.39]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.38...v0.8.39
[0.8.38]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.37...v0.8.38
[0.8.37]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.36...v0.8.37
[0.8.36]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.35...v0.8.36
[0.8.35]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.34...v0.8.35
[0.8.34]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.33...v0.8.34
[0.8.33]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.32...v0.8.33
[0.8.32]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.31...v0.8.32
[0.8.31]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.30...v0.8.31
[0.8.30]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.29...v0.8.30
[0.8.29]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.28...v0.8.29
[0.8.28]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.27...v0.8.28
[0.8.27]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.26...v0.8.27
[0.8.26]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.25...v0.8.26
[0.8.25]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.24...v0.8.25
[0.8.24]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.23...v0.8.24
[0.8.23]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.22...v0.8.23
[0.8.22]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.21...v0.8.22
[0.8.21]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.20...v0.8.21
[0.8.20]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.19...v0.8.20
[0.8.19]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.18...v0.8.19
[0.8.18]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.17...v0.8.18
[0.8.17]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.16...v0.8.17
[0.8.16]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.15...v0.8.16
[0.8.15]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.14...v0.8.15
[0.8.14]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.13...v0.8.14
[0.8.13]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.12...v0.8.13
[0.8.12]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.11...v0.8.12
[0.8.11]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.10...v0.8.11
[0.8.10]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.9...v0.8.10
[0.8.9]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.8...v0.8.9
[0.8.8]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.7...v0.8.8
[0.8.7]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.6...v0.8.7
[0.8.6]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.5...v0.8.6
[0.8.5]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.4...v0.8.5
[0.8.4]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.3...v0.8.4
[0.8.3]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.7.4...v0.8.0
[0.7.4]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.7.3...v0.7.4
[0.7.3]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.29...v0.5.0
[0.4.29]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.28...v0.4.29
[0.4.28]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.27...v0.4.28
[0.4.27]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.26...v0.4.27
[0.4.26]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.25...v0.4.26
[0.4.25]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.24...v0.4.25
[0.4.24]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.23...v0.4.24
[0.4.23]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.22...v0.4.23
[0.4.22]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.21...v0.4.22
[0.4.21]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.20...v0.4.21
[0.4.20]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.19...v0.4.20
[0.4.19]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.18...v0.4.19
[0.4.18]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.17...v0.4.18
[0.4.17]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.16...v0.4.17
[0.4.16]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.15...v0.4.16
[0.4.15]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.14...v0.4.15
[0.4.14]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.13...v0.4.14
[0.4.13]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.12...v0.4.13
[0.4.12]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.11...v0.4.12
[0.4.11]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.10...v0.4.11
[0.4.10]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.9...v0.4.10
[0.4.9]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.8...v0.4.9
[0.4.8]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.7...v0.4.8
[0.4.7]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.6...v0.4.7
[0.4.6]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.5...v0.4.6
[0.4.5]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/charalamposlamprou/k9s-rs/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/charalamposlamprou/k9s-rs/releases/tag/v0.1.0
