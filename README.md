# k9s-rs

A fast, keyboard-driven terminal UI for Kubernetes, written in Rust.

Inspired by [k9s](https://github.com/derailed/k9s). This is an independent rewrite of the idea, not a port of its code.

> **Status:** usable day to day. Feedback and issues welcome.

## Features

- Browse any resource kind, including CRDs, with live updates (watches, no polling);
  a stale watch is flagged and recovers by itself
- k9s-style workflow: `:` commands with arguments and history, `/` regex, fuzzy and
  label filters, single-key actions, jump to owner, copy a name
- Richer views: a grouped explain report, a ranked `:` command list, coloured describe and
  pretty-printed JSON logs
- Logs that resume after a disconnect, shell, describe, YAML, events, edit, delete,
  scale, restart
- Triage: `ctrl-z` faults only, `X` explains what is wrong with an object
- Xray (`x`, `:xray`): how objects relate, as a tree: a workload down to its ReplicaSets
  (with their Rollout roles), pods, containers and what they use; a Secret or ConfigMap up to
  every workload that uses it (scaled to 0 too); an Argo CD app down to its resources
- Pulses (`:pulses`): the cluster's health on one screen: each kind counted by health in
  the tables' colours, node readiness and use, pods restarted in the last hour, and the last
  hour's warnings; `enter` lands on the faults
- Bulk and node operations: marks, bulk delete and kill, cordon and drain, CronJob
  trigger, Deployment rollback
- Background port-forwards (`shift-f`, `:pf`)
- PVC browser (`b` on a PVC): a shell on the volume, mounted read-only in a short-lived
  helper pod that is deleted when you leave
- A config file: defaults, aliases, per-context read-only, guardrails, skins
- CPU and MEM columns for pods and nodes when metrics-server is installed
- Argo CD Applications and Argo Rollouts: sync and health at a glance, the resources an
  app manages, what was deployed and when (with compare and commit links), what changed
  outside git (`D`), an explain that says why it is broken, refresh, sync and terminate, and
  promote, full promote, abort and retry on a Rollout
- History: `h` on a Rollout, Deployment, StatefulSet or DaemonSet shows which images ran in
  each revision; `:helm` lists Helm releases and their revisions (without the `helm` binary),
  and on a revision `m`, `n`, `v` and `D` show its manifest, notes, values and what changed,
  values and Secret data masked until you ask
- Snappy with thousands of pods: in a head-to-head with k9s and sofka it starts fastest,
  uses the least memory and filters fastest, and ties sofka on idle CPU
  ([benchmarks](docs/benchmarks/2026-12-11b-k9s-rs-vs-k9s-vs-sofka.md))
- Safe by default: every destructive action asks first, `--readonly` disables them all,
  and Secrets are never shown decoded unless you ask

## Install

**Homebrew** (macOS, Linux)

```sh
brew tap charalamposlamprou/k9s-rs https://github.com/charalamposlamprou/k9s-rs
brew trust charalamposlamprou/k9s-rs     # Homebrew asks once for third-party taps
brew install k9s-rs
```

**Shell installer** (macOS, Linux)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/charalamposlamprou/k9s-rs/releases/latest/download/k9s-rs-installer.sh | sh
```

**From source**

```sh
cargo install --locked --git https://github.com/charalamposlamprou/k9s-rs
```

Release binaries are static (rustls, no OpenSSL) for macOS (Apple Silicon and
Intel) and Linux (x86_64 and arm64). Windows isn't supported: the shell and
editor hand-off use Unix terminal APIs.

## Usage

```sh
k9s-rs                        # current kubeconfig context
k9s-rs --context kind-dev -n shop
k9s-rs --readonly             # no action can change the cluster
k9s-rs deploy -A              # open deployments, in all namespaces
k9s-rs ctx                    # pick a context first
k9s-rs completion zsh > ~/.zfunc/_k9s-rs
```

`[RESOURCE]` is any name or alias `:` accepts, a CRD's short name included
(it waits for discovery to find those).

With no usable current context (none set, or it isn't in the kubeconfig), or
with `k9s-rs ctx`, k9s-rs starts on the contexts table (the cursor on the
kubeconfig's current context, with no `●`, as nothing is connected) and says
why; `enter` connects. `ctx --context NAME` says so when `NAME` doesn't exist, and a
context that can't be used (an empty entry, say) is reported with its error.
If connecting to one fails, the picker stays up so you can try another. Until
one is picked, resource commands are refused.

### Contexts

`:ctx` (and `k9s-rs ctx`) lists the kubeconfig's contexts, then, after them,
each cluster that has a user of exactly the same name, named after the cluster
(as `aws eks update-kubeconfig` names its contexts) and marked `cluster +
user` — unless a context already uses that cluster or already has that name.
So the EKS clusters `aws eks update-kubeconfig` left behind still show after
`kind` or `make cluster-up` adds a context of its own. These pairs exist only
in k9s-rs's memory (nothing is written for them); they connect like any
context: credential plugins, `--readonly`, `[[context]]` sections (matched on
the cluster name), `:ctx` and `--context <cluster name>` all work.

The list is read from the kubeconfig again each time `:ctx` opens (and on `r`
in the picker, `k9s-rs ctx`'s included), so a context added while k9s-rs runs
— `kind create cluster`, say — shows without a restart. The list from connect
shows at once; the cursor stays on the same context. If the file can't be
read, a warning is flashed and the list stays as it was.

A kubeconfig with no contexts at all (only clusters and users, as left by some
tools) doesn't stop k9s-rs: it starts on the picker of those pairs. With no
such pair, the picker is empty and says how to add a context (`kubectl config
set-context NAME --cluster CLUSTER --user USER`); `q` quits. With a usable
current context, startup connects to it as always. `k9s-rs explain` has no
picker: it names what `--context` can be.

`ctrl-d` on a row of `:ctx` deletes it from the kubeconfig — the only thing
k9s-rs ever writes there, and only what you pick. A confirm (Cancel first)
lists exactly what goes: a context, with its cluster and its user only if no
other context (nor a pair) uses them; a pair, its cluster and its user (unless
a context uses that user). For the current context it says `this is the
current context; k9s-rs stays connected until you switch`. On Delete, every
kubeconfig file in use (`--kubeconfig`, else each file of `KUBECONFIG`, else
`~/.kube/config`) is first copied next to itself as
`<name>.k9s-rs-<YYYYMMDD-HHMMSS>.bak` (mode 0600); then `kubectl config
delete-context`, `delete-cluster` and `delete-user` run as needed (10 s each,
with the same `KUBECONFIG`/`--kubeconfig`, so kubectl edits the file that
holds each entry), stopping at the first failure; a name is passed after `--`,
so one starting with `-` is a name. The flash says `✓ deleted <what> (backup:
<path>)`, or `! kubectl …: <its error>`; when some of it was already removed,
an error that says what was done and where the backup is (`… (done: context
x; backup: …)`); without kubectl, `! kubectl not found: nothing changed`. If
the kubeconfig changed since the confirm, nothing is done. With several
`KUBECONFIG` files, an entry to remove that is in more than one of them is
refused (`<name> is also in <file>: kubectl removes only the first; nothing
changed`): kubectl would delete the first and the other would take its place.
Backups pile up next to the kubeconfig: remove old ones yourself, and mind
shell setups that build `KUBECONFIG` from `ls ~/.kube/*` (they'd pick the
backups up). The picker then shows what remains, pairs included.
`--readonly` refuses it (`read-only mode: changes are disabled`); a context
marked read-only in the config doesn't (the kubeconfig isn't the cluster). A
guardrail with `actions = ["delete"]` and `resources = ["contexts"]` blocks it,
and so does one covering `delete` without `resources` (any resource); its
`contexts` globs match the context being deleted.

### Explain from the command line

`k9s-rs explain` prints the explain view's report (`X`) as text and exits,
without starting the TUI: for scripts, CI and pasting into an issue.

```sh
k9s-rs explain pod/web-1 -n shop        # a bare name is a pod: k9s-rs explain web-1 -n shop
k9s-rs explain deploy/web -n shop       # any resource name or short name: sts/db, cj/nightly, pvc/data
k9s-rs explain --all -n broken          # every pod of the namespace, one report each
k9s-rs explain no/worker-1 --context kind-dev --color never > report.txt
```

It connects like the TUI (same kubeconfig, context and config) but always
read-only. A namespaced target (and `--all`) is looked up in `-n`, else the
context's namespace from the kubeconfig (else `default`); the namespace the
TUI last remembered for the context is not used. With `--all`, reports print as
each is ready, in name order, and a pod deleted since the list is skipped. The output is what the view shows: the title line with the count
(`explain pod/web-1 · 1 finding`), the headline, the findings under their group
headings with `✗ ! i` marks, details indented, then the recent evidence. On a
terminal the details wrap to its width and are coloured; piped, each detail
line stays one line, uncoloured (`--color auto|always|never`; `NO_COLOR` turns
`auto` off). A credential plugin may have the terminal for a login only when
stdin and stdout are both a terminal; otherwise it runs quietly and a failure is
an error. Exit status: `0` nothing found, `1` findings, `2` an error (no
kubeconfig, unknown kind, `pod/x not found in namespace y`).

### Credential plugins

A kubeconfig user with an `exec` credential plugin (`aws eks get-token`,
kubelogin, gke-gcloud-auth-plugin) never gets the terminal while the TUI runs:
k9s-rs runs it as if the kubeconfig said `interactiveMode: Never` (in memory;
the file isn't changed), with its input closed and its output captured, on
connect and when its token is due: once per connect, then a minute before
the token expires by the clock (halfway through, for one that lives under two
minutes; after a laptop's sleep, at once), or once when the server refuses it,
however many requests are made meanwhile. A quiet run that takes over a minute
is stopped.
Plugins that hand out a client certificate (with its key) are left to kube's
own exec support, quiet too.

- At startup, before the TUI, a plugin that fails (an expired SSO session, say)
  runs once more with the terminal so you can log in, then k9s-rs connects
  quietly with what it cached. One that can't start (not installed) is
  reported, not retried.
- In the TUI, a failure on `:ctx` or on a token refresh flashes the plugin's own
  first error line, e.g. `aws: Token has expired and refresh failed (L log in)`,
  and the key grid shows `L log in`. While the login is out, the header says
  `login expired · L` (in the warn colour). After a refresh failure, requests fail at
  once with that message instead of running the plugin again for each one; once
  a minute one request tries it again, and the first that gets through clears
  the failure and the `L` (a login in another terminal counts too).
- `L` (in a table) suspends the TUI and runs the plugin with the terminal: its
  prompts and URLs show (not the credential it prints), and ctrl-c stops the
  plugin, not k9s-rs. After a refresh failure the views stay and their watches
  pick up again; after a failed `:ctx`, the context is connected. A failed
  login waits for enter so you can read why. Nothing is retried by itself.
- A plugin the kubeconfig marks `interactiveMode: Never` is never run with the
  terminal, at startup or on `L`; log in outside k9s-rs, then `:ctx` again.
- **AWS SSO.** When the plugin is `aws` (`aws eks get-token`) and its message
  says the SSO session ran out ("Token has expired and refresh failed", "The
  SSO session associated with this profile has expired or is otherwise
  invalid", "Error loading SSO Token", or one naming `aws sso login`), running
  it again can't help. The error line then reads `AWS SSO session expired — L
  runs aws sso login --profile P`, and `L` runs `aws sso login` (with
  `--profile` from the plugin's `--profile` arg, else its `AWS_PROFILE` env,
  else none, and the plugin's env) with the terminal, as the AWS CLI
  does: it opens the browser and prints its code. When it exits 0, k9s-rs
  retries at once: the views stay after a refresh failure or a failed
  reconnect, and a failed `:ctx` connects. If it fails: `aws sso login failed
  (exit N)`. At startup (before the TUI, like a plugin's login), k9s-rs prints
  `running aws sso login --profile P…`, runs it with the terminal and connects
  quietly once more; only if that fails does it exit, the error ending with
  `AWS SSO session expired: run aws sso login --profile P`. `k9s-rs explain`
  does the same on a terminal, and when piped names the fix. Other plugins
  keep the `L` above.

When the server stops answering at the connection level (refused, unreachable,
DNS, TLS), k9s-rs reads the kubeconfig again, from the second failure in a row
and at most every 5 seconds (only read, never written). If the context's
connection details changed (a kind cluster re-created on a new port, say: its
server and CA), it reconnects to the same context and keeps the views,
namespace, filters and marks: `✓ kubeconfig changed: reconnected to <context>
(<server>)`. If the context is gone, it says so once (`:ctx` to pick another)
and keeps retrying. Refusals (401, 403) and plugin failures don't trigger this.
If connecting with the new details fails, that is flashed once (a credential
plugin's failure reads `reconnecting to <context>: …` and offers `L`, whose
login is followed by the reconnect, keeping the views), and it isn't tried
again until the kubeconfig changes once more (a later change is followed
whether or not you logged in). Running port-forwards stay on the old address: start them
again. A CA is compared by its data or file path, not by the file's contents.

Completions, for `zsh`, `bash`, `fish`, `elvish` or `powershell`:

```sh
k9s-rs completion zsh > ~/.zfunc/_k9s-rs        # with ~/.zfunc in $fpath, before compinit
k9s-rs completion bash > ~/.local/share/bash-completion/completions/k9s-rs
k9s-rs completion fish > ~/.config/fish/completions/k9s-rs.fish
```

| Flag | |
|---|---|
| `[RESOURCE]` | the view to open first (default: pods), e.g. `deploy`, `svc`, `ct` |
| `-A, --all-namespaces` | start in all namespaces (conflicts with `-n`) |
| `--context NAME` | kubeconfig context (default: the current one) |
| `-n, --namespace NS` | namespace to start in |
| `--kubeconfig PATH` | kubeconfig file (default: `$KUBECONFIG`, then `~/.kube/config`) |
| `--readonly` | disable every action that changes the cluster: the keys are gone and the client refuses too |
| `--log-file PATH` | default: `$XDG_STATE_HOME/k9s-rs/k9s-rs.log` (`~/.local/state/k9s-rs/`) |
| `--log-level FILTER` | `info` by default; also `K9SRS_LOG` |

Logs never go to the terminal.

The two rows at the bottom are the key grid: the keys valid in the view on
top, grouped as move/find │ look │ change │ help, with the k9s-rs version at
the bottom right (`v0.13.0 → v0.14.0` when a newer release is out; see
[Config file](#config-file)). Keys that change the cluster are in red, in their own group;
in read-only mode it reads `read-only` instead. The first key of *look* and
of *change* follows the selected row (`X explain` and `p prev logs` on a
pod or container that has restarted (`E events` and `X explain` otherwise); `r drain` on a node, `t trigger` on a cronjob, `^l rollback` on
a deployment); nothing else moves. The grid fills the width: columns give way
from the right of each group, the least used first, and the version before
`/`, `esc` and `^z`. Under 60 columns, or when even each group's first column
doesn't fit, it is a single line. `?` lists every key.

| Key | |
|---|---|
| `:` | command: a resource (`:po`, `:deploy kube-system`, `:svc all`, any CRD by name or short name; add a `/filter` and/or a label selector in any order: `:po shop /web app=web,tier!=db`, `:po -A env in (a,b)`), `:ctx [name]`, `:pf`, `:helm [ns\|-A]`, `:can-i`, `:skin [name]`, `:config`, `:whatsnew` (or `:changelog`), or `:q`. Typing lists up to 10 matching kinds, aliases and commands (your recent commands while the line is empty), then namespaces after a kind (`all` and your favourites first) and contexts after `:ctx`; the best match shows greyed after what you typed. `↑↓` move, `tab` completes, `enter` runs the highlighted one, or exactly what you typed. Opening a namespace that isn't in the cluster's list says so, with a suggestion |
| `enter` | open: a workload's or service's pods, a namespace's pods, a node's pods (in every namespace), a pod's containers, a container's logs, a CRD's objects, a context |
| `y` / `d` | YAML / describe (with events), coloured: field names, failing states (`CrashLoopBackOff`, `Error`, `OOMKilled`, `Ready: false`, a non-zero exit code), healthy ones and Warning events; the text is unchanged, and a Secret's values are still never shown. `/` searches, `n`/`N` jump between matches, `w` wraps |
| `x` | in a table of workloads, pods, Services, Argo CD Applications, Secrets, ConfigMaps, PVCs or ServiceAccounts, or on such a resource among an Argo CD app's resources (a child app: its tree): Xray, how the object relates, as a tree (see [Xray](#xray)). In a Secret's YAML: reveal the decoded values (asks first); again to mask |
| `l` / `p` | logs / previous logs of a pod or container. On a pod with several containers, `l` opens all of them in one view (init containers and sidecars too; the `kubectl.kubernetes.io/default-container` annotation only puts its container first): each line starts with its container's name, padded and coloured, earlier lines merged in time order, and an `— install exited (Completed, code 0) —` line when one ends. There, `c` cycles all → one container → the next, and `/` matches the container name too. One container is always reachable from the pod's containers view (`enter`, then `l`). `p` opens the container that restarted (init containers and sidecars count), asks among them (latest to end first, with how each ended) when several did, and says so when none has. In logs: `f` follow (scrolling up pauses, the title counts the new lines; `G` or `f` follows again), `t` timestamps, `w` wrap, `/` filter, `!` only warnings and errors (with `/` too), `1`-`5` the last 1m, 5m, 15m, 1h, 6h, `0` the tail again, plain lines are coloured amber (warnings) or red (errors) by the same rules as `!`, where a logfmt `level=` or a JSON `level` decides when present, `J` pretty-print JSON lines (`LEVEL message key=value`, the level coloured; the filter and `!` still match the raw line) |
| `X` | explain (not on events): what is wrong with the object, worst first (pods; deployments, statefulsets, daemonsets, replicasets; jobs, cronjobs; PVCs; nodes; recent Warning events for anything else). A headline gives the status and readiness, findings are grouped (containers, scheduling, owner/rollout, volumes, other) with a count in the title, and the last hour's Warning events follow as recent evidence (UTC times, at most 20, then `… N more`). Among the findings: a crash loop or failing init container with its last exit code and restarts, a container that restarted in the last 10 minutes (an older restart shows as an info line, `last restarted 72m ago (Error, exit code 20)`, not counted as a finding, for at most three pods of a workload), and a pod's claims that aren't Bound with the claim's own problem (`ProvisioningFailed: …`); an init container still running after 30 s (`init container wait-for-db still running for 12m; app waits for it`; not a native sidecar), and a run that failed without a restart (a Job's pod); a crashed, failing, stopped or restarted run (crash loops first, older restarts last; three at most) adds its last lines as `last output:`. Exit 137 says what kills (`killed by its liveness probe` with the probe's `checks:` line, as one finding, when its liveness probe is failing; else `killed (SIGKILL) — a failed liveness probe, the node out of memory, or a kill from inside`), exit 143 `stopped (SIGTERM)`; a pod that has ended has no ready count in its headline (`Pod/x is Completed on node`). A pod that can't be scheduled says why in numbers and names (`requests cpu 64, memory 512Gi; largest node allows cpu 8, memory 7.6Gi`, a `nodeSelector` label no node has, `node <n>: taint …:NoSchedule not tolerated`, `node <n>: cordoned`); a failing probe shows what it checks (`checks: GET :8080/healthz every 5s, fails after 3`, `nothing accepts connections on 10.244.1.15:8080 — the app may listen on another port, or only on localhost`, then the ports the container declares); out of memory shows the memory limit and request. A recent-evidence entry a finding already quotes is one line, `(see above)`. `enter` describes what a finding points at (on a restart it opens the previous logs; on a recent-evidence row, the events), `l` the logs, `E` the events, `r` refreshes, `w` wraps |
| `D` | drift, on a resource among an Argo CD app's resources or an app's explain finding about one: the fields Argo CD set that differ live now, against what it last applied (see [Argo CD and Argo Rollouts](#argo-cd-and-argo-rollouts)). `:diff` does the same. In a Helm release's history: what changed between two revisions; there `m`, `n` and `v` show a revision's manifest, notes and values (see [Workload and Helm history](#workload-and-helm-history)). Works with `--readonly` |
| `[` / `]` / `-` | back / forward through the resource commands you typed at `:` (up to 50, repeats stored once); `-` jumps to the view you were on before your last move, and again to return |
| `E` | events of the selected object (a container row: of its pod), newest first, without the event's generated NAME (OBJECT says what each is about). Not on an events table |
| `J` | jump to the controller that owns the selected object (pod to replicaset, replicaset to deployment), filtered to it; `esc` comes back. Not on namespaces, nodes or events |
| `c` | copy the selected name to the clipboard (`pbcopy`, `wl-copy`, `xclip` or `xsel`; else the terminal's OSC 52, and the name is in the message either way). In an app's history: the deploy's compare link; in a workload's history: the revision's images, one per line; in a Helm release's history: the revision number |
| `h` | history. On an Argo CD Application, in its table, its resources (the selected child app's, else the app's) or its explain: its deploy history, newest first, live; `◆` marks the newest deploy when it is the revision the app is synced to. There `c` copies the compare link (what changed since the previous different revision) and `C` the commit link; nothing else acts on a deploy. On a Rollout, Deployment, StatefulSet or DaemonSet (in its table, its explain or its row among an app's resources): its revisions, and `c` copies a revision's images; on a Helm release (`:helm`): its revisions (see [Workload and Helm history](#workload-and-helm-history)). Works with `--readonly` |
| `F` (shift) | in YAML, describe, logs, explain and events: fullscreen, the view alone with no header, breadcrumb or key grid; `esc` or `F` again restores it. In other tables: port-forward the selected pod or service: pick one of its TCP ports (skipped when there is one; a pod declaring none asks for the port), then the local port (pre-filled with the same number, or the number + 8000 below 1024). A service forwards to a ready pod behind it |
| `:config` | the settings in effect for the current context and where each comes from (`--readonly`, a `[[context]]` section by number and match, the top level of the file, or the default), the config file's path (or `not created yet`), and the aliases and guardrails. A document view: `/` searches, `w` wraps, `F` is fullscreen; `e` edits the file (see [Config file](#config-file)) |
| `:can-i` | what you're allowed to do with the kind on top: a table of VERB, RESOURCE, ALLOWED (`yes`, `no`, or `unknown` when the review failed or took over 2 s) and REASON, for get, list, watch, create, update, patch and delete, and the subresources k9s-rs uses: `exec`, `log`, `portforward` and `eviction` on pods, `scale` on Deployments, StatefulSets, ReplicaSets and Rollouts, `status` on Rollouts. In the namespace shown (`all` namespaces too); a cluster-scoped kind (nodes) is asked cluster-wide. `:can-i delete pods [<namespace>\|all]` answers one question on the status line: `yes: you can delete pods in shop` or `no: you can't delete pods in shop` (`pods/exec` works too). Asks the API server for access reviews, which are answered and not stored, so it works with `--readonly` |
| `:whatsnew` | what changed in each version, newest first, from the notes compiled into this build (the running version is marked `(current)`); also `:changelog`. After an upgrade a one-time notice says `updated to vX.Y.Z — :whatsnew shows what changed` (not on a first start or a downgrade). A document view: `/` searches, `w` wraps, `F` is fullscreen. Older notes: [CHANGELOG.md](CHANGELOG.md) and the releases page |
| `:xray` | `:xray <kind> [<namespace>\|all]`: one Xray tree per object of the kind (`:xray rollouts apps`, `:xray secrets`), in the current namespace when none is given (see [Xray](#xray)) |
| `:pulses [namespace\|all\|-A]` | the cluster's health on one screen, in the namespace given (it becomes the scope, as for a kind) or the current one (all namespaces when the scope is all); also `:pulse` (see [Pulses](#pulses)) |
| `:pf` | the port-forwards: target, local address, remote port, open connections, state (`listening` or `error: …`). Outside it, the header counts them (`⇄ 2`) and pod and service rows with one are marked ` ⇄` (` ⇄!` when it fails). `ctrl-d` stops the selected one (no confirmation: nothing in the cluster changes); `esc` goes back |
| `ctrl-z` | faults only: hide rows that are not warning or failing; again to show all. Combines with `/` |
| `space` / `ctrl-space` / `ctrl-\` | mark the row and move down / mark a range from the last mark to the cursor / clear all marks. Marks follow the rows across sorting, filtering and updates; only marked rows that are shown count. In a Helm release's history, two marked revisions are what `D` compares |
| `ctrl-d` | delete the marked rows, or the selected one (asks first, naming the count and the first five; the dialog starts on Cancel) |
| `ctrl-k` | kill, on pods only: delete with a grace period of 0 (same confirmation) |
| `e` | edit in `$KUBE_EDITOR` / `$EDITOR` / `vi`; a rejected change reopens the editor with the error, as `kubectl edit` does |
| `s` | shell into a pod (asks which container) or container; or scale a deployment, statefulset, replicaset (asks for the count, then confirms) |
| `r` | restart a deployment, statefulset, daemonset (asks first); on a node, drain it: cordon, then evict every pod except DaemonSet and static pods, and delete finished (Succeeded or Failed) pods as `kubectl drain` does. The dialog lists the first five pods to evict, how many finished pods it removes, what is skipped, and which pods lose emptyDir data or have no controller. Evictions a disruption budget refuses are retried for 60 s; the message says how many are still blocked. After its eviction is accepted, the drain waits for each pod to terminate (or be replaced under the same name by a new pod), up to 5 minutes from the start; it then says how many pods are gone (and how many of those were finished), and how many are still terminating, which counts as a failure. Pods that arrive after the dialog opened are evicted too |
| `b` | on a PVC: browse the volume in a read-only helper pod (asks first; see [PVC browser](#pvc-browser)) |
| `t` | on a cronjob: run it now, as a Job named `<cronjob>-manual-<time>` with the cronjob's template and owner (asks first) |
| `ctrl-l` | on a deployment: roll back to the ReplicaSet with the highest earlier revision, replacing the pod template; the dialog names the revision and its images (asks first); a paused deployment is refused, and so is a rollback if another rollout lands while the dialog is open |
| `r` / `R` / `s` / `t` | on an Argo CD Application, in its table or its explain: `r` refresh (Argo CD compares it with git again: the `argocd.argoproj.io/refresh: normal` annotation), `R` hard refresh (`hard`: the manifests are generated again), `s` sync to each source's `targetRevision` (a multi-source app's in source order; one with none is left to Argo CD's default, shown as `HEAD`), pruning only if the automated sync policy prunes, with its sync options and retry, as the Sync button does, and `t` terminate the running sync. Each asks first (`Sync out-of-sync to HEAD? prune: off`) and acts on the selected app only, not on marked rows. A sync while an operation runs is refused (`an operation is already running on <app>`), as is a terminate with none running; both are checked again right before the change, which is made only to the version checked. In an app's explain, `r` refreshes the app, then gathers the report again once Argo CD is done (read-only, `r` refreshes the report alone). The row updates as Argo CD acts; a message says what was requested |
| `p` / `ctrl-p` / `a` / `r` | on an Argo Rollout, in its table, its explain or its row among an app's resources: `p` promote (go on past the current pause: a canary's pause step, blue-green's wait, or a pause by hand), `ctrl-p` full promote (skip the remaining steps: all traffic to the new version), `a` abort (traffic back to the stable version), `r` retry an aborted update. Each asks first, naming the Rollout and what happens (`Promote canary-demo past step 1/8 (20%)?`), and is refused when it doesn't apply (`canary-demo isn't paused`, `… has no update to abort`, `… is aborted; retry it first`). Right before each change the Rollout is read again and the change made only to the version read; if it moved on meanwhile nothing is sent, and if the controller keeps rewriting it, three attempts are made in all. A Rollout paused by hand and at a step is resumed, then its pause cleared. In a Rollout's explain, `r` on one that isn't aborted refreshes the report as well. On a pod `p` stays previous logs |
| `u` | on a node: cordon it (mark it unschedulable), or uncordon it if it is cordoned (asks first) |
| `ctrl-e` | compact: hide the header and the key grid in every view (the breadcrumb and messages stay); again to show them |
| `?` | help, opened on the current view's keys (titled by what you are looking at: Pods, Nodes, YAML, Logs…), then Global, Tables, Documents, Logs and `:` commands. `/` searches the keys and descriptions (`enter` keeps the search, `esc` clears it, then closes); `]` / `[` jump to the next / previous section |
| `/` | filter rows as you type: a case-insensitive regex over name, namespace and columns; `/!x` inverts. `/-f text` matches names fuzzily (letters in order); `/-l app=web` filters by label selector on the server (on enter; `esc` clears it) |
| `0`…`9` | namespace: `0` all, `1`–`9` the ones shown beside the breadcrumb |
| `N` `A` `S` `P` `C` `M` (shift) | sort by name, age, status, namespace, CPU, memory; again to reverse |
| `j`/`k`, `↑`/`↓`, `pgup`/`pgdn`, `g`/`G` | move |
| `←` / `→`, `shift-←` / `shift-→` | in a table with columns out of sight (the title shows `‹` / `›`): scroll the columns sideways, NAME (and NAMESPACE) pinned / jump to either end |
| `esc` | clear the filter (then faults), then back |
| `q`, `ctrl-c` | quit |

Below the view, the breadcrumb says where you are (too long, it loses its
start, so the current view stays); a message shows on its
own line under it for a few seconds, marked `✓` (done), `!` (refused: read-only
mode, a guardrail) or `✗` (failed).

Tables update live (Kubernetes watches, no polling) and show the columns
`kubectl get` does; CRDs show their printer columns. Rows are colored by
health: amber for progressing, red for failing, grey for finished. On a narrow
terminal, optional columns (IP, NODE…) give way first, then the rest scroll
sideways; either way the title shows `›` and `→` reaches them. A column cut
to the space left ends in `…`.

A pod that restarted in the last 10 minutes shows `N (Xs ago)` in RESTARTS and
its row turns amber. Deployments, StatefulSets and DaemonSets have a STATUS
column beside READY. In `:ns`, the namespace you are scoped to is marked `●`.
Events open newest first (by LAST SEEN) and have no NAME column.

`:nodes` adds a PODS column: how many pods are scheduled on each node,
finished ones included, counted from a pod watch that runs only while the nodes
table is open (or a view opened from it). It shows `…` until the pods are
listed, and `?` if you may not list pods (the nodes still show). `enter` on a
node lists those same pods, across namespaces, so its count matches PODS.

When the API server stops answering, the table keeps its last rows, dimmed,
and the title shows `⟳ reconnecting <age>`, as does the header; the header says
`✗ unreachable` once every watch has failed to reach the server. A refusal (a forbidden namespace)
isn't called unreachable: the title says `[no access]`, the server's reason
shows in full, wrapped, and the row keys do nothing there (the key grid
drops them). Watches retry with a growing
delay of up to about 10 seconds and the rows go live again as soon as the server is back.

Logs follow through the same trouble: if the stream drops, it reopens where it
left off and marks the gap with `— reconnected —`. While the container is down
and waiting to be restarted, it says so once, with `— container exited (…);
waiting for restart —`. It ends when the pod is gone
or finished, or when that container has terminated and the pod won't restart it.

Secrets are never shown decoded unless you ask: tables show their type and
key count, YAML masks every value (and kubectl's last-applied copy of them),
describe shows sizes, and `x` decodes only after a confirmation. Tables stay fast with 5,000+ pods. Discovery is cached in
`$XDG_CACHE_HOME/k9s-rs/<context>/`, so CRDs complete from the first keypress.

Port-forwards listen on `127.0.0.1` only and run in the background: they
survive navigation and stop on a `:ctx` switch and on exit. Once the listener
is bound, a flash confirms it (`forwarding 127.0.0.1:8080 → pod shop/web-1:80 ·
:pf to manage`). While any run, the header shows `⇄ <n>`, and a pod or service
with a forward has ` ⇄` after its name. If the local port is taken, the input
stays open with the error and nothing is added. A connection that can't reach
the pod flashes a warning once, turns the row's mark into ` ⇄!` and the header
into `⇄ <n> · 1 error` (in the warn colour), and shows `error: …` in `:pf`; the
forward keeps listening and the next connection retries. A client that sends
a request and half-closes still gets the whole reply: after its EOF, the
connection ends when the pod closes or has sent nothing for 30 s. A client that
closes completely is counted in `:pf` for up to 30 s, because the pod isn't
told it left. Forwarding changes nothing in the cluster, so it works in read-only
mode too.

### Metrics

When the cluster serves `metrics.k8s.io` (metrics-server), pods get CPU and MEM columns
and nodes get CPU, MEM, %CPU and %MEM (of allocatable). They refresh every 15 s for the
table on screen. `-` means no sample yet, for example a pod that just started. Without
metrics the columns aren't shown at all, and a metrics-server installed later is picked up
within a minute, with no restart. `C` and `M` (shift) sort by them.

### Argo CD and Argo Rollouts

When the cluster serves `applications.argoproj.io`, `:applications` (or `:app`) lists Argo CD
Applications in whatever namespaces they live in (`-A` works; nothing is pinned to `argocd`).
Everything is read from the Kubernetes objects: k9s-rs never calls Argo CD's API server or git.

- **Table:** sync and health (colour-coded), revision, auto-sync (`on`, `on+prune+heal`,
  `off`), the last sync's result and age, and its message. A latest sync that Failed makes
  the row an error until a later one succeeds.
- **`enter`** shows the resources the app manages (kind, namespace, name, sync, health,
  message). From there `enter`, `d`, `y`, `X`, `D` and `l` work on the resource; on one that
  doesn't exist yet they say so. Changes (`s`, `e`, `ctrl-d`, …) are made from the object's
  own table, except a Rollout's promote, full promote, abort and retry (`p`, `ctrl-p`, `a`,
  `r`), which work on its row. An app deployed to another cluster (`spec.destination` other than
  `in-cluster`) still lists its resources, but they aren't opened or explained here: they
  say which cluster they're in. `esc` goes back. A Rollout among them shows its progress,
  live, before Argo CD's message (`canary step 1/3 · 50% · CanaryPauseStep`), read from the
  Rollouts in its namespace while the view is open.
- **`h` history** (in the table, an app's resources, where a child app's row opens that
  child's, or its explain) lists what Argo CD
  deployed, newest first, from the app's `status.history` (the last 10 successful syncs by
  default; failed ones aren't recorded): DEPLOYED (when the sync finished, not when the
  workloads became healthy), REVISION (a commit's first 7, a tag or chart version as is; a
  multi-source app's first source, then `+N`), BY (`automated` or the user), TOOK, and SOURCE
  (`<path or chart> @ <targetRevision>`). `◆` marks the newest deploy when it is the
  revision the app is synced to (`status.sync.revision`); otherwise nothing is marked. It
  follows the app: a new deploy appears on top.
  `c` copies the compare link between the selected deploy and the previous one with a
  different revision (re-syncs of the same revision are skipped), when both are in the same
  repo; else, and on the oldest, the commit link. `C` copies the commit link. Links are made
  for GitHub and GitLab (github.com, gitlab.com, GitHub Enterprise and self-hosted GitLab:
  any host containing `github` or `gitlab`; https, `git@host:` and `ssh://` repo URLs, without
  their credentials); for a Helm chart, an OCI digest or another host the revision itself is
  copied, and the message says why (`no web link for bitbucket.org`). `esc` goes back.
  An app that isn't fine also gets `last deploy 12m ago at 75e500a (before: 3b2c1d0, 2h ago)`
  in its explain.
- **`D` drift** (or `:diff`) on a resource among an app's resources shows what changed
  outside git: each field Argo CD set whose live value differs, with what Argo CD applied
  (`-`) and what it is now (`+`), compared with the record its apply leaves on the object
  (`kubectl.kubernetes.io/last-applied-configuration`), so no Argo CD login is needed:
  ```
  spec.template.spec.containers[name=guestbook-ui].image
  -  gcr.io/google-samples/gb-frontend:v5      (what Argo CD applied)
  +  nginx:1.27                                (live now)
  ```
  Only fields Argo CD set are compared (defaults the API server added aren't drift; neither
  are `500m` against `0.5`, containers in another order, or what the app's
  `ignoreDifferences` leave out), so fields added by hand aren't shown. A Secret's values are
  never shown, only which fields changed. Without a record (server-side apply, `Replace`) it
  says there's nothing to compare; a resource that doesn't exist yet, that Argo CD would
  prune, or whose record someone else's `kubectl apply` wrote says so. `r` compares again,
  `/` searches, `esc` goes back. In an OutOfSync app's explain, up to 5 OutOfSync resources
  get a note each (`guestbook-ui: 2 fields changed outside git (replicas, image)`); `D` on it
  opens the same view. Git changes not yet synced aren't shown here: `h` has the compare link.
- **`X` explain** says what is wrong, worst first: a failed sync with the resource Argo CD
  rejected, a comparison error (bad repo or path), out-of-sync resources (and that auto-sync
  is off, or on without self-heal so changes made outside git stay), a degraded resource
  down to the pod's reason and last output, a paused Rollout's step, weight and what it
  waits for (`paused at step 1/8 (20%), until promoted`; one still progressing is a note),
  and, on an app-of-apps, the child Applications that are unhealthy. Healthy apps cost no extra reads
  (an app of apps lists its children once). An app on another cluster is explained from its
  own status, without looking its resources up.
  `k9s-rs explain applications/<name> -n <ns>` prints the same report.
- **Managed by Argo CD:** an object whose tracking annotation
  (`argocd.argoproj.io/tracking-id`) or label (`app.kubernetes.io/instance`) names an app,
  and which that app lists among its resources, is managed by it (the label alone says
  nothing: Helm sets it too; a pod never is; nor is an object of an app on another
  cluster). Its explain says so in a note that doesn't count:
  `managed by Argo CD app guestbook (self-heal on): changes made here are undone within
  seconds` (or, without self-heal, `changes here make guestbook OutOfSync until the next
  sync`); `enter` on it opens the app's resources. The confirmations to delete, kill,
  scale, restart, roll back or edit (when a guardrail asks) such an object say first what
  Argo CD will do: `Argo CD (self-heal) will undo this.`, `Argo CD will recreate it.` (a
  delete), or `This makes Argo CD app guestbook OutOfSync.` A warning only: the dialog still
  starts on Cancel. `e` opens the editor with it as the first comment line
  (`# Argo CD app guestbook (self-heal on) will undo changes made here.` or `# Saving this
  makes Argo CD app guestbook OutOfSync.`), from the table or the YAML view. The app is
  looked up then, with one list of the Applications of that name: for at most a second
  before a dialog or the editor (else it opens without the line), and only when the
  cluster serves Applications and the object is tracked.
- **Keys:** `r` refresh, `R` hard refresh, `s` sync and `t` terminate the running sync (see
  the key table). Each asks first, acts on the selected app only, and is refused by
  `--readonly`, a read-only context or a guardrail (actions `refresh`, `sync`, `terminate`).
  The explain view is read-only too in read-only mode: `r` there only refreshes the report.

When `rollouts.argoproj.io` is served, `:rollouts` lists Argo Rollouts, and `enter` shows
their pods (logs from there), as for a Deployment. `X` explains a paused Rollout (the step
and what it waits for), an aborted one with the failed analysis metric and its job's last
output. `p` promotes it, `ctrl-p` fully promotes it, `a` aborts its update and `r` retries an
aborted one (see the key table), there, in its explain and on its row in an app's resources;
each is refused by `--readonly`, a read-only context or a guardrail (actions `promote`, which
covers a full promote, `abort`, `retry`), and a Forbidden answer is shown as the server gives
it. Scale and rollback aren't Rollout actions (`scale isn't available for Rollouts`).

### Xray

`x` on a row (or `:xray <kind> [<namespace>|all]` for every object of a kind) shows how
objects relate, as a tree (`rollouts(apps) › microservice-a › xray`):

```
Rollout web  2/2 Paused, step 1/4, 20%
├─ Service web  ClusterIP
├─ ReplicaSet web-aaa111 (stable)  1/1
│  ├─ Service web-stable  ClusterIP
│  └─ Pod web-aaa111-x1  1/1 Running
│     ├─ Container app  Running
│     │  └─ Secret db-creds  [env]
│     └─ ServiceAccount default  [serviceAccount]
├─ ReplicaSet web-bbb222 (canary)  1/1
│  ├─ Service web-canary  ClusterIP
│  └─ Pod web-bbb222-y1  1/1 Running
└─ 2 old ReplicaSets  (+)
```

- **Down** from a Deployment, Rollout, StatefulSet, DaemonSet, ReplicaSet, Job, CronJob, Pod
  or Service: ReplicaSets with their roles (`stable`, `canary`, `active`, `preview`, `old` for
  a Rollout, as `h` names them; `current`, `old` for a Deployment; old empty ones folded
  together), CronJob → Jobs, pods, their containers (init ones marked) and what each uses:
  ConfigMaps and Secrets from `env`, `envFrom` and volumes (projected and CSI too), then the
  pod's own ServiceAccount, `imagePullSecrets` and claims. A Service sits under the workload
  whose pods it selects, or under the one ReplicaSet it selects (a canary Service).
- **Up** ("used by") from a Secret, ConfigMap, PersistentVolumeClaim or ServiceAccount: every
  workload whose pod template uses it, even when it runs no pods (`0 pods (scaled to 0)`, a
  suspended CronJob, a finished Job), and every pod that does, under its owners, each with how
  (`env`, `envFrom`, `volume`, `imagePullSecrets`, `serviceAccount`). Nothing: `not used by any
  pod in <ns>`. The `default` ServiceAccount lists 50 workloads, folded.
- **Argo CD apps:** the app's resources (from its status, fetched in every namespace they are
  in), each workload expanded as above; child apps folded, fetched when opened with `space`;
  an app on another cluster lists its resources without opening them.
- Every line has the object's state in the table colours. `enter` opens the object as its own
  table does (a workload's pods, a pod's containers, an app's resources, else YAML), `X`
  explains it, `y`/`d` YAML and describe, `l` logs (a pod, or the container); `space` folds,
  `/` filters (keeping what matches are under), `ctrl-z` shows only what is unhealthy, `r`
  fetches again. No key changes anything.
- It is a snapshot, not a watch: one list per kind per namespace, a few at a time, 5 s each.
  A list that is refused shows as `can't list rollouts: forbidden` above the tree, built from
  the rest. Secrets are only ever listed by name (metadata only, annotations dropped): their
  values never reach k9s-rs. Works with `--readonly`.

### PVC browser

`b` on a PVC row (in `:pvc`) opens a shell on the volume, to see what is on it and how full
it is, without writing a pod manifest:

- **Asks first**, naming the helper pod, where it runs and its image:
  `Browse PVC shop/data-0? Starts pod k9s-rs-browse-data-0-x7k2p on kind-worker with image
  busybox:1.36, volume read-only; deleted when you leave.` The dialog starts on Cancel.
- **The helper pod** `k9s-rs-browse-<pvc>-<5 random letters or digits>` (labels
  `app.kubernetes.io/managed-by=k9s-rs`, `k9s-rs.io/browse=<pvc>`) mounts the claim at
  `/data` **read-only** (both the volume and the mount), with no service account token and
  no `fsGroup` (which could change ownership on the volume). It runs as user 65534 with no
  privilege escalation, all capabilities dropped, the runtime's default seccomp profile and
  a read-only root filesystem, so a namespace that enforces Pod Security "restricted"
  accepts it. It asks for 10m CPU and 16Mi memory (64Mi limit), and has a 1 s grace
  period, so a delete takes it away at once (its `sleep` ignores the polite signal).
- **Where:** a ReadWriteOnce claim in use is attached to one node, so the helper runs on
  the node of the pod using it; otherwise anywhere. Refused, with the reason: a claim that
  isn't Bound (`data-0 is Pending, nothing to browse`) and a ReadWriteOncePod claim in use
  (`data-0 is ReadWriteOncePod and in use by pod web-0`). While you browse a ReadWriteOnce
  claim, the helper holds it on that node too: the app's pod can't be moved to another node
  (rescheduled, drained) until you leave.
- **Starting:** up to 60 s for the pod to run, with `browse: starting <pod>…` (and what it
  waits on) on the status line; `esc` cancels. An image that can't be pulled, a refusal by
  admission (Pod Security, a policy engine), a pod still unschedulable or not running after
  60 s ends the start with the cleanup first, then the reason (the pod's own, the API's, or
  its last Warning event): `browse failed (helper pod deleted): ImagePullBackOff: …`, or
  `browse failed (nothing created): …` when the API refused the pod.
- **The shell** starts in `/data` and shows `df -h .` first. Files owned by root and not
  readable by others need `pvc_browser_root = true` (the pod then runs as user 0, still
  read-only; "restricted" refuses it). With every capability dropped, root reads only what
  root owns (or group 0 or anyone may read): another user's private files stay unreadable. To copy a file out, while the shell is open, from another terminal:
  `kubectl cp <namespace>/<pod>:/data/<file> .` (the image needs `tar`; busybox has it).
- **Cleanup:** the pod is deleted when you leave the shell (`✓ browse: helper pod deleted`),
  when the start is cancelled or fails, when the context is switched while it starts, and
  when k9s-rs quits with one alive (best effort, up to 2 s; also on SIGTERM or SIGHUP, a
  closed terminal, even with the shell open). Cleanup works even if the context became
  read-only meanwhile. If it couldn't delete the pod, the message leads with that:
  `browse: helper pod <ns>/<pod> NOT deleted: <why>`. If k9s-rs is killed (SIGKILL), the
  pod stops by itself within the hour (`activeDeadlineSeconds: 3600`, `sleep 3600`) but
  then stays as a finished (Failed or Succeeded) pod until deleted:
  `kubectl delete pods -l app.kubernetes.io/managed-by=k9s-rs` removes any left.
- **Refused** by `--readonly`, a read-only context and guardrails with the action `browse`.
  A guardrail matches it on the PVC: `resources = ["pods"]` doesn't cover it,
  `resources = ["persistentvolumeclaims"]` (or omitted) does.
- **Config** (top level and per `[[context]]`, shown in `:config`):
  `pvc_browser_image = "busybox:1.36"` (any image with `sh`; a private registry's copy where
  Docker Hub isn't reachable) and `pvc_browser_root = false`.

### Pulses

`:pulses [namespace|all]` (or `:pulse`) answers "is anything wrong here, and where?" on one screen, for the
current namespace (`pulses(apps)`), or every namespace when the scope is all (`pulses(all)`):

```
╭ pulses(all) ─────────────────────────────────────────────────────────────────╮
│2 failing · 3 progressing · 1 node not ready  (Rollouts still loading…)       │
│CPU 42% MEM 54% · busiest CPU node-a 90% · MEM node-b 88%                     │
│                                                                              │
│Nodes 4 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇  Pods 10 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇  Deployments 3 ▇▇▇▇▇▇▇▇▇▇  │
│✓2 ◐1 ✗1                  ✓7 ◐1 ✗1 ●1               ✓2 ◐1                     │
│not ready 1 cordoned 1    pending 1 ↻1/1h …                                   │
│StatefulSets 0            DaemonSets 2 ▇▇▇▇▇▇▇▇▇▇▇  Jobs 2 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇  │
│                          ✓2                        ✗1 ●1                     │
│CronJobs 2 ▇▇▇▇▇▇▇▇▇▇▇▇▇  PVCs 3 ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇  Argo CD apps no access    │
│✓2                        ✓2 ◐1                                               │
│suspended 1 active 1      pending 1 bound 2                                   │
│Rollouts …                                                                    │
│                                                                              │
│Warnings (last hour)  4                                                       │
│BackOff ×12           pod/apps/api-crash   Back-off restarting failed con…  2m│
│FailedScheduling ×3   pod/apps/worker-new  0/4 nodes are available: 1 nod…  9m│
│BackoffLimitExceeded  job/apps/migrate     Job has reached the specified … 25m│
│NodeNotReady          node/node-d          Node node-d status is now: Nod… 40m│
╰──────────────────────────────────────────────────────────────────────────────╯
```

- **The headline** counts what the tiles count: `All healthy`, or the failing, progressing
  and not-ready nodes, worst first, each in its colour, then the kinds still loading. A
  cordoned node is shown on the Nodes tile but not counted in the headline: cordoning is a
  choice, not a fault.
- **Node use**, with metrics-server: the cluster's CPU and memory (summed use over summed
  allocatable, over the nodes sampled) and the busiest node of each, every 15 s as the tables
  poll; `no metrics-server` without it.
- **A tile per kind**: Nodes (cluster-wide), Pods, Deployments, StatefulSets, DaemonSets,
  Jobs, CronJobs, PVCs, and Argo CD apps and Rollouts when their CRDs are served. Each has its
  total and a bar of the shares, its counts by the health the tables colour rows by (`✓` ok,
  `◐` progressing, `✗` failing, `●` done), and its own breakdown, problems first so a
  narrow tile drops only the benign ones: nodes not ready and cordoned; pods pending,
  restarted in the last hour (`↻N/1h`) and running; CronJobs suspended and active; PVCs
  pending, lost and bound; Argo CD apps out of sync and synced. In a namespace, the Argo CD
  apps tile (`Argo CD apps → apps`) counts the Applications deploying into it in this cluster
  (`spec.destination.namespace`, with the destination `in-cluster` or
  `https://kubernetes.default.svc`), wherever they live (usually `argocd`), so it watches
  Applications in every namespace; if that list is refused it counts the Applications in the
  namespace itself, as `Argo CD apps`. Every other tile counts by the object's own namespace. A kind
  with nothing is `0`, one you may not list `no access` (left out of the headline), one
  still loading `…`; a dropped watch shows `⟳` and its age, as tables do, until it resumes.
- **Warnings**: the Warning events of the last hour, newest first; the same reason on the
  same object is one line, whose message and how often (`×12`, shown above 1) are its newest
  event's, not a sum: kubelet's `Failed` events for one unpullable image read `Failed ×7
  pod/default/mypod Error: ImagePullBackOff`; as many as fit.
- **Keys**: arrows or `h` `j` `k` `l` move across the tiles and down into the warnings; `enter`
  on a tile opens that kind's table in the same scope, with faults only (`ctrl-z`) on when the
  tile has failing or progressing rows (on `Argo CD apps → ns`: `:apps` in all namespaces,
  filtered to exactly the apps it counts, by name alone, shown as `^(a|b)$` and cleared by
  `esc`; nothing while it loads, and a note when no app deploys there); `enter` on a warning opens its object's table,
  filtered to it, in its namespace; `0`–`9` switch the namespace as in tables (`0` all,
  `1`–`9` the namespaces beside the breadcrumb) and read the pulses again there, in place,
  the focus kept on its tile; `r` reads everything again; `esc` goes back. No key
  changes anything; works with `--readonly`.
- It is live: one watch per kind (and one for Warning events) while the screen is open, all
  stopped when it closes. Secrets are never watched. 5,000 pods and 1,000 warnings draw in
  under half a millisecond a frame (release build).

### Workload and Helm history

`h` on a Rollout, Deployment, StatefulSet or DaemonSet (in its table, its explain, or its row
among an Argo CD app's resources) lists its revisions, newest first, live
(`rollouts(apps) › microservice-a › history`), from the objects that hold them: a Rollout's or
Deployment's ReplicaSets, a StatefulSet's or DaemonSet's ControllerRevisions (only those it
owns). REVISION, CREATED, IMAGES (the containers' images, the first then `+N`), PODS
(`ready/replicas`, for ReplicaSets) and STATE: `stable`, `canary`, `aborted` or `old` for a
canary Rollout (`active`, `preview` for a blue-green one), `current` or `old` otherwise; `◆`
marks the one running. After a rollback the reused ReplicaSet keeps its own creation time, so
CREATED can be older than the row below it. `c` copies the selected revision's images, one per
line. Nothing else acts on a revision (rollback is Deployment's `ctrl-l`, as before).
Kubernetes keeps about 10 old revisions (`revisionHistoryLimit`). A workload that isn't fine
also gets `last change: revision 5 (nginx:1.27.3), 12m ago; before: revision 4 (nginx:1.27.2)`
in its explain (`rolled back` in place of the age after a rollback).

`:helm` lists the Helm releases in the current namespace (`:helm shop`, or all with `:helm -A`;
`0`-`9` switch, as in a resource list): NAME, NAMESPACE, REVISION, STATUS, CHART, APP VERSION
and UPDATED, the latest revision of each, live, as `helm list` has them (uninstalled ones kept
with `--keep-history` are hidden). `enter` or `h` opens a release's revisions: REVISION,
UPDATED, STATUS, CHART, APP VERSION and Helm's DESCRIPTION, `◆` on the deployed one; `c` copies
the revision (for `helm rollback`). They are read from Helm's own records, the Secrets (and
ConfigMaps, when you may read them) labelled `owner=helm`: no `helm` binary is run. A record
holds the release's values, which may be secrets; for these lists k9s-rs decodes only the
chart's name and versions and the revision's status, description and time, and shows, keeps or
logs nothing else (a record that doesn't decode shows `-`). Without access to Secrets, `:helm`
says so, with the server's reason. Helm keeps 10 revisions by default (`--history-max`).

On a revision in that history:

| Key | Shows |
|---|---|
| `m` | `manifest: web rev 3`: every object Helm deployed, as it rendered them; each Secret's `data` and `stringData` values `••••` |
| `n` | `notes: web rev 3`: the chart's notes (`(no notes)`); any value you set (a string of 6 characters or more, or its base64) that they print is `••••` |
| `v` | `values: web rev 3 (user)`: the values set for the revision (`helm get values`), every key shown; by default (`helm_values = "secrets"`) only what looks like a secret is `••••` (numbers too; `true`/`false`/`null` stay shown). **By key**, compared lower-case without `-`, `_`, `.`, trailing digits and then a trailing `value`/`values` (`rootTokenValue`, `token2`), with everything under it: exactly `password`, `passwd`, `pwd`, `pass`, `passphrase`, `secret`, `token`, `credential`, `credentials`, `apikey`, `accesskey`, `secretkey`, `privatekey`, `encryptionkey`, `clientsecret`, `auth`, `authorization`, `basicauth`, `dsn`, `connectionstring`, `cookie`, `salt`, `jwt`, `tlskey`, `sshkey`, `securejsondata`, `masterkey`, `license`, `licensekey`, `appkey`, `servicekey`, `secretkeybase`, `sig`, `signature`; ending in `password`, `passwd`, `secret`, `token`, `apikey`, `accesskey`, `privatekey`, `credentials`, `connectionstring`, `secretkey`, `masterkey`, `signingkey`, `licensekey`, `fernetkey`, `hmackey`, `encryptionkey`, `sshkey`, `tlskey`, `routingkey`, `integrationkey`, `consumerkey`, `secretkeybase`, `bindpw`, `passphrase`, `accountkey`, `dsn`; or with a last word (camelCase or after `-`, `_`, `.`) of `pass`, `pwd`, `pw`, `password`, `passwords`, `passwd`, `secret`, `secrets`, `token`, `tokens`, `credential`, `credentials`, `cookie` (`adminPwd`, `DB_PASS`, `erlangCookie`). Also the `value` beside a `name` so named (env pairs), and a list item after a `--<such name>` item (`["--token", "x"]`). Not a bare `key`/`name`/`value`, a name starting with `existing` (`existingSecret`: a Secret's name, shown even under `auth`) or ending in `pullSecrets`. **By value**, whatever the key: a PEM block; a JWT anywhere; a password hash (`$2a$`/`$2b$`/`$2y$`, `$apr1$`, `$1$`, `$5$`, `$6$`, `$y$`, `$argon2…$`, `{SHA}`/`{SSHA}`); a URL with a password (`postgres://u:p@h`) or a token as its user (`https://ghp_…@github.com`, a Sentry DSN), a Slack or Discord webhook, or a URL path segment of 20+ letters and digits mixed (`:` allowed: Telegram's `bot<id>:<token>`); a whole value of `Bearer`/`Basic`/`token` and 8+ characters; a value starting with a known prefix (`ghp_`, `gho_`, `ghs_`, `ghu_`, `ghr_`, `github_pat_`, `glpat-`, `glrt-`, `gldt-`, `glptt-`, `xoxb-`, `xoxp-`, `xoxa-`, `xoxe`, `xapp-`, `sk-` (not a lower-case dashed name like `sk-cluster-01`), `sk_live_`, `sk_test_`, `rk_live_`, `rk_test_`, `npm_`, `SG.`, `AKIA`, `hvs.`, `hvb.`, Rancher's `token-…:`); a string (a config, multi-line too: YAML, TOML, INI, HCL, JSON, `KEY=v`, `--flag=v` or `--flag v`, a query `?token=`, a connection string `;Password=`/`AccountKey=`) that sets a key named as above, or holds an env pair so named, to something other than `true`/`false`/`null`/`""`; a random-looking token of 32+ characters (whitespace removed, so wrapped base64 too) of letters and digits mixed with `+/=_-` (and `.~:` when it mixes upper and lower case and isn't a host name or image reference), not a lower-case dashed name or UUID, a path (`/…`) or an `arn:`. **Accepted risks** in this mode (they show): tokens under 32 characters without a known prefix, secrets used as map keys, secrets in XML, SQL or `requirepass`-style configs, tokens that are bare UUIDs, and secrets under unusual key names. For production contexts set `helm_values = "strings"` (every string `••••` except an image reference, the top-level `nameOverride`/`fullnameOverride`, numbers, booleans and `null`) or `"all"` (every value), e.g. in a `[[context]]` matching `*prod*`; a `:config` change applies to open views too. `a` switches to `(computed)`, the chart's defaults with yours merged in (maps merge, lists and the rest are replaced, a `null` removes the key) |
| `D` | `compare: web rev 2 → 3`: what changed from the revision before (by number), or between the two marked with `space`: `Values (user)` by path (`- db.password: ••••`, `+ …`; `- image.tag: 1.1`, `+ image.tag: 2.0` in clear, as in `v`), then `Manifest` by object (`Deployment shop/web`: `added`, `removed`, or a line diff; `values changed (x shows them)` when only masked values did); `No differences.` when nothing did. On the first revision it says there is none before it |

They are documents: `/` searches, `w` wraps, `F` is fullscreen, `esc` goes back. `x` shows the
values as they are, after asking, in that view only; `x` again, or leaving the view, masks
them. `r` reads the record again. The record (two for `D`) is read when the view opens, one get
each with a 5 s limit, kept only while the view is open and never logged. Nothing here changes
anything: there is no rollback or uninstall (use `helm`). All of it works with `--readonly`; no
watch runs unless one of these views is open.

### Config file

Optional. k9s-rs reads `--config PATH`, else
`$XDG_CONFIG_HOME/k9s-rs/config.toml`, else `~/.config/k9s-rs/config.toml`.
A missing file is fine; with neither `HOME` nor `XDG_CONFIG_HOME` set, none is
read (with a warning). Broken TOML stops startup with the line that's wrong,
and a value of the wrong type with its section (`context 2: …`). An unknown
key is only a warning, shown once at startup.

`:config` shows the file's path (or `not created yet`) and the settings in
effect with where each comes from. `e` there opens the file in
`$KUBE_EDITOR`, `$EDITOR` or `vi` (a missing file starts as a commented
example of every key, and its directory is made when you save). A file that
still starts with the help comments an older k9s-rs wrote, unedited, opens with
the current help in their place and the rest as it was, and saving it flashes
`config saved; its help comments were updated` (quitting without writing,
say `:x` on an unmodified buffer, leaves the file and its old help as they
were). The editor
works on a copy: the real file is replaced, atomically, only by text that
parses, so a broken edit is never saved. One that doesn't parse reopens with
the error at the top (`# error: …`, naming the line); fix it, or save it
again unchanged to give up, which leaves the file as it was and flashes
`config edit discarded: <error>`. A saved file applies at once, without a
restart: aliases, guardrails, the context's alias, the skin and
`readonly`. A change to `readonly` applies in place, with no reconnect: the
cluster client refuses (or allows) changes from then on, and your views,
namespace, port-forwards and running actions stay as they were.
`--readonly` still wins. `e` works in read-only mode too: it changes the
file, not the cluster. A symlinked config is written through to the file it
points at, which is created if it doesn't exist yet. If a valid edit can't
be saved (say the file is read-only), the config is left as it was and your
edit is kept in `config.toml.k9srs-failed` beside it; the error names the
file, and `:config` shows `kept edit: <path>` for as long as it exists. A later
successful save does not remove it (the editor opens the config, not the kept
copy): delete it yourself when you're done with it. Before a context is picked, `:config` shows only the top-level
settings.

```toml
default_namespace = "shop"     # where to start (-n / -A still win)
default_view = "deployments"   # what to open (a positional RESOURCE still wins)
readonly = false               # --readonly always wins
skin = "auto"                  # auto | dark | light | high-contrast
update_check = true            # look for a newer release once a day
helm_values = "secrets"        # what a Helm values view hides until x: secrets | strings | all
pvc_browser_image = "busybox:1.36"  # the PVC browser's helper pod image
pvc_browser_root = false       # run it as root (still read-only; "restricted" refuses it)

[aliases]                      # :web opens `pods shop app=web`; :web /x adds a filter
dp = "deployments"
web = "pods shop app=web"

[[context]]                    # per context, matched by glob on its name;
match = "*prod*"               # for each key, the first section that sets it wins
readonly = true
skin = "light"
default_namespace = "payments"
alias = "payments-eu"          # a short name for a long context name
helm_values = "all"            # stricter Helm values masking here
```

Once a day at most, in the background, k9s-rs asks GitHub's API for the
latest release (`api.github.com/repos/charalamposlamprou/k9s-rs/releases/latest`,
with a 3 s timeout), through the proxy `HTTPS_PROXY` / `ALL_PROXY` name
(`NO_PROXY` honoured) as the cluster connection does; with a proxy it can't
tunnel through (not `http://`), it doesn't check rather than go around it.
When it is newer, the version at the bottom right reads
`v0.13.0 → v0.14.0`, the `?` help title names it, and `:config` says
`newer release: v0.14.0 — brew upgrade k9s-rs`. The time of the last check
and its answer are kept in `update.toml` beside `state.toml`, so the notice
shows at once on later starts. Any failure (offline, rate-limited, an odd
answer) is silent, and nothing waits for it. `update_check = false` turns it
off, as does setting `K9SRS_NO_UPDATE_CHECK`; it is also skipped when stdout
is not a terminal.

A context's `alias` is the short name shown for it; without one, an EKS ARN,
a GKE name or a `kind-` context is shortened to its cluster name. Context
badges are gone: an old config's `badge` and `badge_color` keys are ignored,
and `:config` says you can remove them. To guard a production context, make it
`readonly` (the header then says `READONLY`) or add a guardrail.

The header has two zones: on the left, the context pill (` payments-eu `, on
the same grey for every context) and the namespace, in bold accent text; on the right, the connection (`● live`, `⟳ reconnecting 12s`,
`✗ unreachable`, `○ connecting` before anything has answered, or `○ no context`
on the `:ctx` picker before you pick one), `READONLY`, `⇄ <n>` (`⇄ <n> · 1 error` when a forward fails), then the user and cluster when
they differ from the context, and `k8s 1.31`. On a narrow header the k8s
version, cluster and user give way first, then the forwards' error words and the connection
shorten, and the alias loses its start (`…ments-eu`);
then `⇄ <n>` goes and a long namespace loses its start too. The context pill, the
namespace, `READONLY` and the connection symbol always show. The connection follows the watches,
those of the nearest table below on a view without one (YAML, describe, logs,
explain, `:ctx`, `:pf`): a version call that failed doesn't make it red once rows arrive, and it is
retried until `k8s` shows. k9s-rs's own
version is in the `?` help title. The `:ctx` picker marks the
current context with `●` (and in bold, with the cursor starting on it), and
lists each context by its alias, the aliases in one column, then its
namespace, its cluster and,
dim, the full name when the alias doesn't already say it (an EKS ARN loses its
start first on a narrow terminal), so you see what you are switching into
before you switch. The terminal's title says the same:
`k9s-rs: <alias>/<namespace>` (`all` for all namespaces); the old title is
restored on exit, and while a shell or an editor has the terminal (the title
it sets there doesn't outlive it).

A context's `readonly`, `skin`, `default_namespace` and alias are applied again on
every `:ctx` switch, so moving from a read-only context to a writable one
brings the write keys back, unless you started with `--readonly`. The cluster
client gets the same read-only setting the header shows.

An alias can't replace a built-in name: that alias is ignored, with a warning
at startup. One hidden by a custom resource found later is ignored too, but
silently.

The namespaces beside the breadcrumb, and the one you were last in, are remembered
per context in `$XDG_STATE_HOME/k9s-rs/state.toml` (`~/.local/state/…`). The
remembered namespace is used when neither `-n` nor the config names one. With
neither `HOME` nor `XDG_STATE_HOME` set, nothing is remembered. Two copies of
k9s-rs share the file: each save changes only its context's entry, under
`state.toml.lock` (a lock older than a few seconds, or dated in the future, is
taken over); a save that finds it held is skipped, with a log line. A file that
can't be parsed is kept as `state.toml.bak` before it's replaced.

### Guardrails

`[[guardrail]]` sections in the config file stop or slow down changes before
any dialog opens:

```toml
[[guardrail]]
contexts = ["*prod*"]         # globs; omitted = any
namespaces = ["*"]            # a node or other cluster-scoped object matches only "*" or omitted
resources = ["deployments"]   # any name of the kind (deploy, dp, Deployment, deployments.apps); case is ignored; "contexts": ctrl-d in :ctx
actions = ["delete", "kill"]  # delete kill edit shell scale restart cordon drain trigger rollback refresh sync terminate promote abort retry browse
deny = true                   # or: confirm = "type-name"
reason = "never delete in prod"
```

Every matching rule applies and a deny wins: the action is refused with
`blocked by guardrail: <reason>`, and a drain or rollback asks the cluster
nothing. A rule for `delete` covers `kill` too (a kill is a delete with a
grace period of 0); one for `kill` covers only kill. Likewise a rule for
`cordon` covers `drain`, which cordons first; one for `drain` covers only
drain. On an Argo CD Application, `refresh` covers a hard refresh too, and
`sync` and `terminate` are their own. On an Argo Rollout, `promote` covers
a full promote too, and `abort` and `retry` are their own. `browse` (the PVC browser) is
matched on the PVC, not on the helper pod it creates. A drain is checked against the node, not the pods it evicts: their
namespaces' `delete` rules don't apply (an eviction still respects
PodDisruptionBudgets). Deleting a namespace is matched by its own name, so
`namespaces = ["payments"]` protects deleting `payments` as well as what is in
it. `resources = ["contexts"]` with `delete` is about `ctrl-d` in `:ctx`,
which deletes from the kubeconfig; a rule without `resources` that covers
`delete` applies to it too. `contexts` then matches the context being deleted,
and `confirm = "type-name"` wants its name typed. `confirm = "type-name"` makes the dialog's button wait until the object's
name is typed (for marked rows, their count); edit and shell, which otherwise
don't ask, get that dialog too. Rules only add caution: with none matching,
everything works as above, and read-only mode still refuses first.

### Skins

`skin = "auto"` (the default), `"dark"`, `"light"` or `"high-contrast"`, at
the top of the config file or in a `[[context]]` section; a context's skin
applies whenever you switch to it. `auto` asks the terminal for its
background color (OSC 11) once at startup and uses `dark` when it doesn't
answer (tmux, some terminals). The query ends with a request every terminal
answers, so the wait stops at that answer, after at most 1 s; a slow reply
(over SSH) is still used, and never left on screen. When every
configured skin is set explicitly the terminal isn't asked, and a later
`:skin auto`, or a config reload that brings in `auto`, means `dark`; the
terminal is never asked mid-session. So on a terminal that doesn't answer
(the start then waits the full second), set a top-level `skin` other than
`auto`, with no `[[context]]` setting `skin = "auto"`, to skip the detection
entirely (a `skin` in every `[[context]]` isn't enough: the top level still
defaults to `auto`). `high-contrast` sticks to the 16 basic colors, with
bold on the selection and errors; it is meant for dark backgrounds, and on a
light one its grey and light hues depend on your terminal's theme.

`:skin <name>` switches live, until the next `:ctx`; `:skin` alone says which
is on.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings

# A throwaway KinD cluster with its own kubeconfig (~/.kube/config is untouched);
# `up` also installs metrics-server v0.7.2
scripts/dev-cluster.sh up && scripts/dev-cluster.sh seed
scripts/dev-cluster.sh faults   # one broken object per failure mode, in namespace faults
scripts/dev-cluster.sh argo     # Argo CD v2.13.2 + Argo Rollouts v1.7.2, with healthy and broken Applications and Rollouts (needs internet)
cargo run -- --kubeconfig .dev/kubeconfig
scripts/dev-cluster.sh down

# Screenshots in colour (PNG + text) of scripted scenes, each in a fresh terminal (needs uv)
uv run --with pyte --with pillow scripts/tui_snap.py --out snaps \
  -s 'pods | wait:Running ; shot' \
  -s 'explain | wait:Running ; keys:/my-pod<enter> ; keys:X ; sleep:3 ; shot' \
  -- k9s-rs --readonly -n my-namespace pods

# Drive the TUI headless and print the screen (needs uv)
uv run --with pyte scripts/tui_drive.py -s 'wait:k8s v1' -s screen -s 'keys:q' -s exit \
  -- target/debug/k9s-rs --kubeconfig .dev/kubeconfig
```

The plan and milestone status are in [docs/PLAN.md](docs/PLAN.md). The head-to-head
benchmark against k9s and sofka is `scripts/bench-tui.py`; results are in
[docs/benchmarks](docs/benchmarks).

## Releasing

Every PR merged into `main` cuts a release. `tag-on-merge.yml` bumps the
version (patch by default; label the PR `release:minor` or `release:major`,
or `release:skip` to merge without releasing), pushes the `vX.Y.Z` tag and
dispatches `release.yml` (cargo-dist), which builds every target and publishes
the GitHub release and the shell installer. `publish-homebrew.yml` then commits
the updated formula to `Formula/` in this repo.

Each PR description needs a `## What's new` section (the PR template has one):
a few `- ` bullets saying what a user gets, in plain words. The `What's new`
check fails without it (it only blocks the merge if branch protection makes it
a required check), and on merge `tag-on-merge.yml` copies the bullets into
`CHANGELOG.md` under `## vX.Y.Z — <PR title>` in the release commit, so the
notes ship in the binary. PRs that don't release are exempt: `release:skip`
PRs and docs-only PRs (only `*.md` / `docs/` changes). If a PR merges anyway
without a usable section, the release uses one bullet with the PR title.
A failed `tag-on-merge.yml` run can simply be re-run: it resumes the release
its PR already committed instead of cutting another.

## Built with

[ratatui](https://ratatui.rs), [kube-rs](https://kube.rs), [tokio](https://tokio.rs)

## License

[MIT](LICENSE)
