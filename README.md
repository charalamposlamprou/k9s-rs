# k9s-rs

A fast, keyboard-driven terminal UI for Kubernetes, written in Rust with
[ratatui](https://ratatui.rs) and [kube-rs](https://kube.rs). It looks and
works like classic k9s; the code is an independent implementation.

![The pods table: failing pods in red, a pending one in amber](docs/images/pods.png)

- Every kind the server offers, CRDs included, with kubectl's own columns.
- Live tables from watches, never polling. A broken watch is marked stale
  and recovers by itself.
- Describe, YAML and logs views, events, namespaces and contexts.
- A frame costs the same with 50 rows or 5,000: rows are formatted once,
  when the watch delivers them, and only the rows on screen are drawn.

Status: early, with the views and actions of the original plan in place; see
the [changelog](CHANGELOG.md).

## Screenshots

**Pulses** (`:pulses`): the cluster's health on one screen, with the last hour's warnings.

![Pulses: each kind counted by health, then the warnings](docs/images/pulses.png)

**Describe** (`d`): a crashing pod, what is wrong in red.

![Describe: a pod and its containers, with conditions, volumes and events beside them](docs/images/describe.png)

**Xray** (`x`): how an object relates, here a canary Rollout.

![Xray: a Rollout with its stable and canary ReplicaSets, Services and pods](docs/images/xray.png)

**Commands** (`:`): any kind by name or short name, completed as you type. The list shows each
kind's group and how many there are in the current namespace.

![The command prompt listing kinds with their group and count](docs/images/command.png)

### Design

The Figma mockups the look is based on, with made-up data. The app differs in
details, such as the keys in the header.

<table>
<tr>
<td width="50%"><a href="docs/images/design/pulses.png"><img src="docs/images/design/pulses.png" alt="Design mockup: Pulses"></a><br><sub>Pulses</sub></td>
<td width="50%"><a href="docs/images/design/pods.png"><img src="docs/images/design/pods.png" alt="Design mockup: Pods"></a><br><sub>Pods</sub></td>
</tr>
<tr>
<td width="50%"><a href="docs/images/design/describe.png"><img src="docs/images/design/describe.png" alt="Design mockup: Describe"></a><br><sub>Describe</sub></td>
<td width="50%"><a href="docs/images/design/command.png"><img src="docs/images/design/command.png" alt="Design mockup: Command prompt"></a><br><sub>Command prompt</sub></td>
</tr>
<tr>
<td width="50%"><a href="docs/images/design/logs.png"><img src="docs/images/design/logs.png" alt="Design mockup: Logs"></a><br><sub>Logs</sub></td>
</tr>
</table>

## Install

With Homebrew, on macOS or Linux:

```sh
brew tap charalamposlamprou/k9s-rs https://github.com/charalamposlamprou/k9s-rs
brew install k9s-rs
```

`brew upgrade k9s-rs` picks up new releases.

With the shell installer, on macOS or Linux (it puts the binary in
`~/.cargo/bin`):

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/charalamposlamprou/k9s-rs/releases/latest/download/k9s-rs-installer.sh | sh
```

Each [release](https://github.com/charalamposlamprou/k9s-rs/releases) also
has the archives on their own.

From source, with Rust 1.88 or later:

```sh
cargo install --git https://github.com/charalamposlamprou/k9s-rs k9s-rs
```

## Usage

```sh
k9s-rs                      # the current kubeconfig context
k9s-rs --context prod-eu    # another context
k9s-rs -n shop              # start in a namespace
k9s-rs -A                   # start in all namespaces
k9s-rs --readonly           # never change the cluster
k9s-rs ctx                  # pick a context first
k9s-rs deploy -A            # open deployments first, in all namespaces
```

Shell completion:

```sh
k9s-rs completion zsh > ~/.zfunc/_k9s-rs        # with ~/.zfunc in $fpath, before compinit
k9s-rs completion bash > ~/.local/share/bash-completion/completions/k9s-rs
k9s-rs completion fish > ~/.config/fish/completions/k9s-rs.fish
```

| Flag | |
|---|---|
| `[RESOURCE]` | the view to open first (default: the config's `view`, else pods) |
| `--context NAME` | kubeconfig context (default: the current one) |
| `-n, --namespace NS` | namespace to start in |
| `-A, --all-namespaces` | start in all namespaces |
| `--readonly` | disable every action that changes the cluster: the app doesn't offer them and the client refuses them too |
| `--kubeconfig PATH` | kubeconfig file (default: `$KUBECONFIG`, then `~/.kube/config`) |
| `--config PATH` | config file (default: `~/.config/k9s-rs/config.toml`) |
| `--log-file PATH` | log file (default: `~/.local/state/k9s-rs/k9s-rs.log`) |
| `--log-level FILTER` | `info` by default; also `K9SRS_LOG` |

With `k9s-rs ctx`, or when the kubeconfig has no usable current context,
k9s-rs starts on the contexts table and connects to the one you pick.

When the API server stops answering (checked every 10 s), tables keep their
last rows, dimmed, the title says `⟳ reconnecting <age>`, and the header
`✗ unreachable`; once it answers again every watch starts afresh. A refusal
(a forbidden namespace) says `[no access]` and shows the server's reason.

While the server doesn't answer, the kubeconfig is read again too. When it
names another server or certificate authority for the context (a kind cluster
made again, say), k9s-rs connects to that one and keeps the views, the namespace
and the filters. Port-forwards are stopped, as the pods they led to are gone.

Discovery is cached in `~/.cache/k9s-rs/<context>/` (or under
`$XDG_CACHE_HOME`), so the first view, a CRD included, opens before discovery
answers; a fresh discovery replaces it as soon as it does. A CRD added to the
cluster (or deleted, or serving another version) while k9s-rs runs shows within
a few seconds. Without the right to watch CRDs, the cluster is asked again when
you type a name k9s-rs doesn't know.

The log goes to `~/.local/state/k9s-rs/k9s-rs.log` (or under
`$XDG_STATE_HOME`), never to the terminal; set `K9SRS_LOG=debug` for more.
Object contents, secrets included, are never written to it.

### Contexts

`:ctx` reads the kubeconfig each time it opens, so a context added while k9s-rs
runs is there. After the contexts come the clusters that have a user of exactly
the same name and no context, as `aws eks update-kubeconfig` names both. They are
marked `cluster + user` and connect like a context; nothing is written for them.

`ctrl-d` takes a context out of the kubeconfig. The dialog says what goes: the
context, and its cluster and user unless something else uses them. Each file it
changes is first copied beside itself as `<file>.k9s-rs-<time>.bak` (readable by
you only), and nothing is changed when the file isn't what the dialog showed any
more, when another program has it locked, or when an entry is in two files of
`KUBECONFIG`. As with `kubectl config`, comments in the file are lost.
`--readonly` refuses it, and a guardrail with `actions = ["delete"]` and
`resources = ["contexts"]` can. This is all k9s-rs ever writes there.

## Explain from the command line

`k9s-rs explain` prints the `X` report and exits, for scripts, CI and issues:

```sh
k9s-rs explain web-1 -n shop            # a bare name is a pod
k9s-rs explain deploy/web -n shop       # any resource name or short name
k9s-rs explain --all -n shop            # every pod of the namespace
k9s-rs explain no/worker-1 --color never > report.txt
```

It connects as the TUI does (kubeconfig, `--context`) and only reads. The
namespace is `-n`, else the context's. Exit status: `0` nothing found, `1`
findings, `2` an error. Colour is on for a terminal unless `NO_COLOR` is set
(`--color auto|always|never`).

## Keys

| Key | Does |
| --- | --- |
| `:pods`, `:deploy`, `:svc`, `:certificates` … | browse a kind by plural, singular, short name or alias |
| `:pods kube-system`, `:pods -A` | … in a namespace, or all (`all` too) |
| `:po shop /web app=web` | … with a namespace, a `/filter` and a label selector, in any order |
| `:ns` | namespaces; `enter` switches to one |
| `:ctx`, `:ctx NAME` | contexts, `enter` switches to one, `ctrl-d` deletes it from the kubeconfig (asks first, see [Contexts](#contexts)); or switch straight to NAME |
| `esc` | clears the filter, selector or marks, then goes back: out of a view, and from the first one to what the last `:` command replaced |
| `[` / `]` / `-` | back / forward through the commands you typed at `:` (up to 50); `-` returns to the view before your last move, and again to come back |
| `:pulses` | the cluster at a glance: a headline (`All healthy`, or failing, progressing and nodes not ready, worst first; kinds still loading), the cluster's CPU and memory in use with the busiest node for each (or `no metrics-server`), a tile per kind (Nodes, Pods, Deployments, StatefulSets, DaemonSets, Jobs, CronJobs, PVCs, and Argo CD apps and Rollouts where the cluster has them) counted by health with its own breakdown, problems first (nodes not ready and cordoned; pods pending, restarted in the last hour `↻N/1h` and running; cron jobs suspended and active; claims pending, lost and bound; apps degraded, missing, with a failed sync, out of sync and synced; rollouts degraded and paused), then the last hour's warnings, a reason repeated on an object as one line with its count (`BackOff ×12`) and newest message. In a namespace, the apps counted are those that deploy into it, wherever they live. On a small screen the tiles drop their bars and zeros. Arrows or `h j k l` move across the tiles and down into the warnings; `enter` on a tile opens its kind in the same scope, faults only when it has problems; `enter` on a warning opens its object's table filtered to it; `0`–`9` switch the namespace; `r` reads everything again |
| `0` … `9` | all namespaces, or one of the recent ones |
| `↑` `↓` `j` `k`, `pgup` `pgdn`, `g` `G` (`home` `end`) | move |
| `/regex` | filter rows; `esc` clears it |
| `/!regex`, `/-f text` | hide the rows that match; match names fuzzily (the letters in order) |
| `/-l app=web` | label selector, sent to the server; `esc` clears it |
| `ctrl-z` | faults only (warning and error rows) |
| (pods, nodes) | CPU and MEM columns when metrics-server answers, refreshed every 15 s |
| (nodes) | a PODS column: the pods scheduled on each node, from a pod watch open only with the table (`…` until listed, `?` if you may not list pods) |
| `N` `A` `S` `P` `C` `M` | sort by name, age, status, namespace, CPU, memory; again to reverse |
| `←` / `→` | scroll columns out of sight sideways (`‹` / `›` in the header); NAME and NAMESPACE stay |
| `space` / `ctrl-space` / `ctrl-\` | mark a row / mark from the last mark to the cursor / clear the marks |
| `s` | elsewhere: scale (deployments, stateful sets, anything with a scale subresource) |
| `r` | rollout restart (deployments, stateful sets, daemon sets) |
| `c` | copy the name (or the marked names; in describe or YAML, the text) |
| `shift-f` | port-forward a pod or a service (`local:remote`, on localhost; a service goes through one of its running pods, on the target port); forwarded rows show `⇄`, the header counts them; `:pf` lists them, `ctrl-d` there stops one |
| `u` / `r` (nodes) | cordon or uncordon / drain: cordon, evict every pod but DaemonSet and static ones, delete finished pods (asks first; drains are typed out in prod) |
| `t` (cronjobs) | run it now: a Job `<cronjob>-manual-<time>` from its template, owned by it (asks first) |
| `ctrl-l` (deployments) | roll back to the replica set with the highest earlier revision; the dialog names it and its images; refused when paused or if another rollout lands first |
| `b` (pvcs) | browse the claim: a busybox pod mounts it read-only at `/data` (on the node already using it), a shell opens there, and the pod is deleted when you leave (asks first). It runs as root, to read every file; where Pod Security or a policy refuses that, as nobody, without privileges |
| `ctrl-k` | kill pods: delete with no grace period (asks first, like delete) |
| `ctrl-d` | delete the marked rows, or the selected one (asks first; in a "prod" context, type the name or the count) |
| `d`, `y` | describe, YAML; in either, or in explain, `d`, `y`, `X` and a pod's `l` open the others about the same object. Describe shows what the object is and how it does (a pod's or workload's containers, a service's ports, a node's resources), then conditions, volumes and events (newest first), side by side from 143 columns on; the YAML has every field |
| `X` | explain: what is wrong with the object, worst first, in groups (containers, scheduling, owner and rollout, volumes, node): crash loops with the exit code's meaning (out of memory with the limits, killed by the liveness probe, SIGTERM) and the last output, image pulls, config errors, recent and older restarts, readiness probes and what they check, why a pod can't be scheduled in numbers and names (requests against the largest node, a nodeSelector label no node has, cordoned nodes, taints not tolerated), claims not bound, stuck rollouts, failed jobs and cron runs, node conditions; any other kind lists its warnings. The last hour's warning events follow as evidence. `r` refreshes |
| `h` | on a Deployment, StatefulSet, DaemonSet or Argo Rollout: its revisions, newest first (REVISION, AGE, IMAGES, PODS, STATE with `◆ current`; for a Rollout `◆ stable`, `canary` and `old`, or `◆ active` and `preview`), from the ReplicaSets or ControllerRevisions it owns; `c` copies the selected revision's images, one per line. After a rollback the reused ReplicaSet keeps its own age |
| `x` | Xray: how the object relates, as a tree. Down from a Deployment, Rollout, StatefulSet, DaemonSet, ReplicaSet, Job, CronJob, Pod or Service: the Services selecting it, ReplicaSets (`current`/`old`; a Rollout's `stable`/`canary` or `active`/`preview`, with the Services pointed at each; old empty ones folded), Jobs, pods, containers and what each uses (ConfigMaps and Secrets by name from `env`, `envFrom`, volumes, projected and CSI; the ServiceAccount, `imagePullSecrets`, claims). Up from a Secret, ConfigMap, PVC or ServiceAccount: every workload and pod that uses it, and how. From an Argo CD app: what it manages, each workload with its own tree; `x` on a child app opens that one's, and an app on another cluster is listed from its status, opening nothing. Lines are coloured by state; `enter` opens a container's logs, a pod's containers, a workload's or Service's pods, an app's resources, and the YAML of anything else; `d` describe, `y` YAML, `X` explain, `l` logs, `/` filters (keeping what matches are under), `ctrl-z` unhealthy only, `r` reads again. `:xray <kind> [ns\|all]` shows a tree per object (apps: every namespace unless you name one). The tree follows the cluster: it is read again within seconds of one of its objects changing (less often when reading takes long), the cursor staying on its line; Secrets are never listed |
| `:can-i` | what you may do with the kind on top: VERB, RESOURCE, ALLOWED (`yes`, `no`, or `unknown` when the review failed or took over 2 s) and the server's REASON, for get, list, watch, create, update, patch and delete, plus the subresources k9s-rs uses (`exec`, `log`, `portforward`, `eviction` on pods; `scale` on Deployments, StatefulSets and ReplicaSets), in the namespace shown. `:can-i delete pods [ns\|all]` answers one question on the status line (`pods/exec` works too). Access reviews are answered, not stored, so it works read-only |
| `:config` | the settings in effect for the current context and where each comes from (`--readonly`, a `[contexts."name"]` section, the top level, or the default), the config file's path (or `not created yet`), when it was last reloaded or why it couldn't be, the context sections, aliases and skin; `e` edits the file, which applies when it is saved |
| `:whatsnew` | what changed in each version, newest first, from the notes compiled in (the running version marked `(current)`); also `:changelog`. After an upgrade a one-time notice says `updated to vX.Y.Z — :whatsnew shows what changed` |
| `:helm [ns\|-A]` | Helm releases (NAME, NAMESPACE, REVISION, STATUS, CHART, APP VERSION, AGE; uninstalled ones hidden), read from Helm's own records (Secrets labelled `owner=helm`), no `helm` binary. Both lists follow the cluster: a watch that sends the records' names only says when to read again, and `r` does so now. `enter` opens a release's revisions (`◆` on the deployed one; `c` copies the revision); there `m` manifest (Secret data `••••`), `n` notes (values you set that they print `••••`), `v` values you set (what looks like a secret `••••`: by key name such as `password`, `adminPwd`, `DB_PASS`, `apiKey`, env pairs and `--token` flags, or by value: PEM blocks, JWTs, URLs with a password, known token prefixes, password hashes, configs setting such keys, long random tokens); `a` switches to the computed values; `D` compares the revision with the one before (or two marked with `space`): values you set by path (masked as in `v`), then the manifest by object (`added`, `removed`, a line diff, or `values changed (x shows them)` when only masked values did); `x` shows values as they are (asks first), `r` reads again. Records are read per view and never logged. `ctrl-l` on an older revision rolls the release back to it, see [Helm rollback](#helm-rollback) |
| `e` | edit in `$KUBE_EDITOR`, `$EDITOR` or `vi`; a refused change reopens the editor with the reason, saving it unchanged gives up |
| `x` | in a secret's describe or YAML: show the values decoded (asks first), or mask them again |
| `E` | events about the selected object |
| `J` | jump to the owner (pod to replica set to deployment), alone in its view; `esc` comes back |
| `l` / `p` | logs / previous logs of a pod; with several containers, `l` shows them all in one view (each line marked with its container, earlier lines in time order) and `p` asks which |
| `l` | on a Deployment, StatefulSet, DaemonSet, ReplicaSet, Job, Rollout or Service (also among an app's resources and in Xray): the logs of all its pods in one view, see [Logs of a workload](#logs-of-a-workload) |
| `s` | on a pod: a shell in it (bash, else sh; `exit` comes back) |
| `enter` | open: a workload's or service's pods (by its selector), a node's pods (every namespace), a pod's containers, a container's logs, a CRD's objects, a namespace, a context; anything else is described |
| `esc` | back |
| `F` | in describe, YAML, logs and events: the view alone, no header or crumbs; `esc` or `F` again |
| `ctrl-e` | compact: no header in any view; again to bring it back |
| `?` | help: every key of the view you are on, then the rest; `/` searches it. The header names the same keys, as many as fit |
| `/text` | in describe, YAML and help: keep the lines with it; `esc` clears |
| `q`, `ctrl-c` | quit |

In the logs view: `f` follow or pause, `w` wrap, `t` timestamps, `p` the
previous run of the container, `c` all → one container → the next, arrows to scroll,
`1`–`5` only the last 1m, 5m, 15m, 1h or 6h (`0` the tail again),
`J` JSON lines as `LEVEL message key=value`,
a dropped stream reopens where it left off and says `— reconnected —`, and
a crashed container that will be restarted says `— container exited (…);
waiting for restart —`;
`/text` keep matching lines, `!` only warnings and errors (by the level word,
a logfmt `level=` or a JSON `"level"`); `esc` clears them.

### Logs of a workload

`l` on a workload or a Service follows all its pods at once, earlier lines in
time order. Each line starts with the end of its pod's name, and the container
when the pod has several. In an Argo Rollout the pod's role goes in front, with
a colour of its own, to compare an update with what it replaces:

```
stable x7k00 INFO GET /checkout 200 in 48 ms
canary x7k99 ERROR GET /checkout 500: connection refused
```

`c` goes from all of them to one role (`stable`, `canary`; `active`, `preview`),
then to one pod at a time; `/` matches the role and the pod's whole name too.
The view follows the workload: a new pod joins once its container starts, one
that is deleted leaves, and a canary that is promoted becomes `stable`, each
with a note between the lines. Init containers are left out; `l` on the pod has
them. At most 20 containers are followed, those of the newest pods that have
started, each role in turn; the title says when that isn't all (`20 of 34
pods`). A pod that can't start says why. `p` is for one pod's logs only.

### Helm rollback

`ctrl-l` on an older revision of a release (`:helm`, `enter`) runs `helm rollback`, the only
thing k9s-rs uses `helm` for. The dialog says first how the chart changes, how many values and
which objects, never a value; `D` on two marked revisions shows more. It is refused when the
context is read-only, by a guardrail on `rollback`, when `helm` isn't installed, when the
kubeconfig's context leads to another server than the one k9s-rs is connected to, and when the
release has another newest revision by the time you confirm. Once started, `helm` runs to its
end even if you quit: stopped halfway, a release stays locked.

## Argo CD and Argo Rollouts

Everything is read from the Kubernetes objects: k9s-rs never calls Argo CD's
API server or git.

When the cluster serves `applications.argoproj.io`, `:applications` (or
`:app`) lists Argo CD Applications wherever they live (`-A` works): SYNC and
HEALTH, REVISION (a commit's first 7), AUTO-SYNC (`on`, `on+prune+heal`,
`off`), the LAST SYNC's result and its message. A failed latest sync makes the
row an error until one succeeds; Degraded or Missing is an error, Progressing,
Suspended or OutOfSync a warning.

`enter` on an app shows the resources it manages (KIND, NAMESPACE, NAME,
SYNC, HEALTH, MESSAGE), read again every 5 s while shown (`r` now, except on a Rollout). A Rollout
among them shows its progress before Argo CD's message (`canary step 1/3 ·
50% · CanaryPauseStep`). There `enter` opens the resource's own table filtered
to it (a child app: its resources), `d`, `y` and `X` describe, show and
explain it, `l` opens a pod's logs. A resource that doesn't exist yet says so;
an app deployed to another cluster lists its resources and says which cluster
they're in, without opening them.

`h` on an app (in its table, or a child app among an app's resources) lists
what Argo CD deployed, newest first, from the app's `status.history`:
DEPLOYED, REVISION (a commit's first 7; a multi-source app's first, then
`+N`), BY (`automated` or the user), TOOK and SOURCE (`<path or chart> @
<targetRevision>`); `◆` marks the newest deploy when it is the revision the
app is synced to. It follows the app. `c` copies the compare link from the
previous deploy of a different revision (same repo), else the commit link;
`C` copies the commit link. Links are made for GitHub and GitLab hosts (https,
`git@host:` and `ssh://` URLs, credentials dropped); for a chart, a digest or
another host the revision itself is copied, saying why.

`D` on a resource among an app's resources (or `:diff`) shows what changed
outside git: each field Argo CD set whose live value differs, with what Argo
CD applied (`-`) and what it is now (`+`), compared with the record its apply
leaves on the object (`kubectl.kubernetes.io/last-applied-configuration`), so
no Argo CD login is needed:

```
spec.template.spec.containers[name=web].image
-  nginx:1.27-alpine      (what Argo CD applied)
+  nginx:1.28-alpine      (live now)
```

Only fields Argo CD set count (defaults the API server added aren't drift,
nor `500m` against `0.5`, nor containers in another order, nor the app's
`ignoreDifferences` JSON pointers). A Secret's values are never shown, only
which fields changed. Without a record (server-side apply, Replace) it says
there's nothing to compare; a resource not created yet says so. `r` compares
again.

`X` on an app explains what is wrong, worst first: a failed sync with the
resources Argo CD rejected, comparison and spec errors, the resources out of
sync (and what auto-sync means for them: off, on without self-heal so changes
outside git stay), degraded resources (up to three workloads explained down to
the pod's reason and last output), unhealthy child apps, a note per
out-of-sync resource that drifted (`web: 2 fields changed outside git
(replicas, image)`), and, when it isn't fine, the last deploy. An app on
another cluster is explained from its own status. `X` on a Rollout says where
it is paused and until when (`paused at step 1/4 (20%), until promoted`), why
it aborted with the failed analysis metric, and what is wrong with its pods.
`k9s-rs explain app/<name> -n <ns>` prints the same report.

On an app, `r` refreshes (Argo CD compares it with git again: the
`argocd.argoproj.io/refresh: normal` annotation), `R` hard-refreshes (`hard`:
the manifests are generated again), `s` syncs to each source's
`targetRevision`, pruning only if the automated policy prunes, with its sync
options and retry, and `t` terminates the running sync. Each asks first
(`Sync OutOfSync app argocd/cart to each source's targetRevision? prune:
off`), acts on the selected app only, and is refused when read-only. A sync
while an operation runs is refused, as is a terminate with none running; both
are checked again right before the change, which is made only to the version
checked.

When `rollouts.argoproj.io` is served, `:rollouts` (or `:ro`) lists Argo
Rollouts: STRATEGY, STATUS (Paused amber, Degraded red), the canary's STEP and
WEIGHT, READY and IMAGE. `enter` shows a Rollout's pods, as for a Deployment.
`p` promotes it past its pause (a canary's pause step, or a pause by hand),
`ctrl-p` fully promotes it (all traffic to the new version), `a` aborts its
update (traffic back to the stable version) and `r` retries an aborted one. All
four work on its row among an app's resources too (on the other rows there `r`
reads the list again), unless the app is on another cluster. Each asks first
(`Promote rollout shop/web past step 1/4 (20%)?`), is refused when it doesn't
apply (`web isn't paused`, `… has no update to abort`, `… is aborted; retry it
first`) or when read-only, and changes only the version read (three tries if
the controller keeps rewriting it).

**Managed by Argo CD:** an object whose tracking annotation
(`argocd.argoproj.io/tracking-id`) or label (`app.kubernetes.io/instance`)
names an app, and which that app lists among its resources, is managed by it
(the label alone says nothing: Helm sets it too; a pod never is; nor is an
object of an app on another cluster). Its explain says so in a note that
doesn't count (`managed by Argo CD app web (self-heal on): changes made here
are undone within seconds`). The confirmations to delete, kill, scale, restart
or roll back such an object say what Argo CD will do (`Argo CD app web
(self-heal) will undo this.`, `… will recreate it.` for a delete, or `This
makes Argo CD app web OutOfSync.`), and `e` puts it as the editor's first
comment line. A warning only; the lookup takes at most a second, and only
when the cluster serves Applications.

`scripts/dev-argo.sh` adds minimal Argo CRDs and a few Applications and a
Rollout to the dev cluster (no Argo running; `down` removes them).

## Config

`~/.config/k9s-rs/config.toml` (or under `$XDG_CONFIG_HOME`), all optional:

```toml
namespace = "shop"                 # where to start
view = "deploy"                    # the first view (any kind, or "pulses")
favourites = ["default", "kube-system"]   # namespace keys 1-9
readonly = false
skin = "classic"                   # classic | dark | light | high-contrast
update_check = true                # look for a newer release once a day

[aliases]
dp = "deployments"
cert = "certificates.cert-manager.io"

[[context]]                        # per context, matched by glob on its name;
match = "*prod*"                   # for each key, the first section that sets it wins
readonly = true                    # never change these clusters
namespace = "payments"
alias = "payments-eu"              # a short name shown for the context
skin = "high-contrast"             # a skin for these contexts

[contexts."kind-dev"]              # one context by its exact name (checked first)
namespace = "shop"

# instead of skin = "…", colours over a skin, 256-colour indexes or white/black/reset:
# [skin]
# base = "light"
# label = 214
```

The file is read again when it changes and applies within a second or so:
read-only contexts, guardrails, aliases, skins and context names at once; a
context's `namespace` and the first `view` on the next context switch. Open
views, the namespace you are in and port-forwards stay as they are. A file
with an error (or a deleted one) changes nothing: the old settings hold, the
error shows, and `:config` keeps it. A reload never lifts `--readonly`, and a
confirmation open while the rules change has to be asked for again.
`update_check` and the top-level `namespace` count when k9s-rs starts.

`:skin` names the skins and `:skin <name>` switches to one until the next
context switch, when the context's own skin (else the top-level one) applies
again. Colour names in `[skin]`: `label`, `value`, `key`, `dim`, `border`, `title`, `namespace`,
`ok`, `error`, `warn`, `done`, `cursor_bg`, `cursor_fg`, `logo`, `crumb_bg`,
`crumb_current_bg`, `crumb_fg`.

A context's `alias` is what the header and `:ctx` show for it; without one,
an EKS ARN, a GKE name or a `kind-` context is shortened to its cluster's
name. `:config` shows which section each setting came from.

The namespace to start in is `-A`, else `-n`, else the context's
`namespace`, else the top-level one, else the one you were last in on that
context, else the kubeconfig's. The last namespace and the recent ones (the
`1`–`9` keys) are remembered per context in `~/.local/state/k9s-rs/state.toml`. One the cluster
doesn't have (a typo, or deleted since) gets no key and isn't remembered; without the
right to list namespaces, whatever you open is. Unknown keys or
bad values are reported when the app starts and otherwise ignored.

### Update notice

Once a day at most, in the background, k9s-rs asks GitHub's API for the latest
release (`api.github.com/repos/charalamposlamprou/k9s-rs/releases/latest`,
3 s timeout, through the proxy `HTTPS_PROXY`/`ALL_PROXY` names). When it is
newer, the header's version reads `0.8.10 → 0.9.0` and `:config` says
`Newer release: v0.9.0 — brew upgrade k9s-rs`. The last check and its answer
are kept in `update.toml` beside `state.toml`, so the notice shows at once on
later starts. Failures are silent and nothing waits for it. `update_check =
false` in the config, or `K9SRS_NO_UPDATE_CHECK` set, turns it off; it is
also skipped when stdout isn't a terminal.

### Credential plugins

A kubeconfig user with an `exec` credential plugin (`aws eks get-token`,
kubelogin, gke-gcloud-auth-plugin) never gets the terminal: k9s-rs runs it as
if the kubeconfig said `interactiveMode: Never` (in memory; the file isn't
changed), its input closed and its output captured. k9s-rs never logs in and
never prompts. When the plugin fails, k9s-rs stays on the context and says what
to run until it works:

- `AWS credentials expired or missing: run aws sso login --profile P` when the
  plugin is `aws`, its profile (its `--profile`, else `AWS_PROFILE` in its env,
  else in yours) is an SSO one in `~/.aws/config` (or `AWS_CONFIG_FILE`), and
  the plugin's message is a credential one (or empty);
- `AWS credentials expired or missing: <the plugin's first line>` for other
  AWS credential failures;
- `credentials: <the plugin's first line>` for anything else.

Log in in another terminal: k9s-rs tries again every 10 seconds and connects by
itself (`✓ connected to <context>`). The plugin's output is never logged.

### Guardrails

`[[guardrail]]` sections stop or slow down changes before any dialog opens:

```toml
[[guardrail]]
contexts = ["*prod*"]         # globs; omitted = any
namespaces = ["*"]            # a node or other cluster-wide object matches only "*" or omitted
resources = ["deployments"]   # any name of the kind (deploy, Deployment, deployments.apps);
                              # "helm" for Helm releases (rollback)
actions = ["delete", "kill"]  # delete kill edit shell scale restart cordon drain trigger
                              # rollback refresh sync terminate promote abort retry browse
                              # port-forward
deny = true                   # or: confirm = "type-name"
reason = "never delete in prod"
```

Every matching rule applies and a deny wins: the action is refused with
`blocked by guardrail: <reason>`, and a rollback asks the cluster nothing. A
rule for `delete` covers `kill` too, `cordon` covers `drain`, `refresh` an Argo
CD hard refresh and `promote` a Rollout's full promote. Deleting a namespace is
matched by its own name as well. `confirm = "type-name"` makes the dialog wait
until the object's name is typed (for marked rows, their count); edit and
shell, which otherwise don't ask, get that dialog too. The scale and
port-forward dialogs take the replicas or the ports first, then the name.
Rules only add caution; read-only mode still refuses first. `:config` lists
them.

## Secrets

Secret values are never shown unless you ask: describe shows only their
sizes, and YAML masks them (`••••`, not base64, which hides nothing), until you
press `x` in either and confirm. The `last-applied-configuration` annotation of a secret
(which holds its data in plain text) stays hidden until then too. `x` again
masks them. Helm documents work the same way. Editing a secret (`e`) opens it
in full, base64-encoded, as `kubectl edit` does.

## Development

```sh
cargo test                          # unit, state machine, snapshot and pty tests
scripts/dev-cluster.sh up --metrics # a kind cluster with broken workloads
cargo run -- --context kind-k9srs-dev -n shop
scripts/dev-cluster.sh down
```

The workspace is split so the logic is testable without a cluster:

| Crate | Holds |
| --- | --- |
| `model` | rows, tables, sort and filter, health, column fitting, kinds, log buffer: no I/O |
| `app` | the state machine: `update(event) -> effects`, nothing else |
| `cluster` | the `Cluster` trait, its kube-rs implementation, and a fake |
| `runtime` | carries effects out against a `Cluster` |
| `ui` | draws the app state with ratatui; reads, never changes it |
| `k9s-rs` | the binary: flags, config, terminal loop |

Every merged pull request that changes the program is released: a patch by
default, or sized with a `release:minor` or `release:major` label;
`release:skip` merges without a release. Pull requests touching only docs or
`.github` never release (and docs-only ones skip CI).

Views are covered by insta snapshots at 120×30 and 80×24; 80×24 is the
smallest supported terminal.

## License

Apache-2.0
