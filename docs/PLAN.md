# k9s-rs plan

A keyboard-driven Kubernetes terminal UI in Rust. It's inspired by
[k9s](https://github.com/derailed/k9s) and keeps the workflow k9s users know
(`:` commands, `/` filter, single-key actions, `esc` to go back). It's a
clean-room rewrite: no k9s code, config formats or visuals are copied.

> **For a new session:** check the milestone table under [Status](#status) first, then the
> open PRs (`gh pr list`). Each milestone section lists its exit criteria.

## Status

| # | Milestone | Status | PR |
|---|---|---|---|
| 0 | Plan + scaffold | done | #1 |
| 1 | Scaffold: terminal lifecycle, CLI, logging, header, CI | done | #2 |
| 2 | Discovery, `:` command mode, live generic table | done | #3 |
| 3 | Per-kind columns, sort, filter, namespaces, 5k-pod performance | done | #4 |
| 4 | Read actions: YAML, describe, logs, drill-down, `:ctx` | done | #5 |
| 5 | Write actions: delete, edit, scale, restart, shell, `--readonly` → **MVP** | done | #6 |
| 6 | Release pipeline (cargo-dist, Homebrew, tag-on-merge) | done (first release v0.1.0) | #7 |
| 7 | Trust the screen: live/stale badge, auto-resume, context picker at startup, CLI | done | #9 |
| 8 | Triage: `ctrl-z` faults, `X` explain, `E` events | done | #10 |
| 9 | Find things faster: `/-l`, `/-f`, command args, history, jump to owner, copy | done | #11, #12 |
| 10 | Bulk and node operations: marks, bulk delete, kill, cordon/drain, trigger, rollback | done | #13 |
| 11 | Port-forwards: `shift-f`, background forwards, `:pf` | done | #14 |
| 12 | Config and safety: config file, aliases, per-context read-only, guardrails, skins | done | #15 |
| 13 | UI/UX pass: learn from k9s and sofka, then make it better | done | #19 |
| 14 | Header redesign: two zones, context pill (badges dropped later) | done | #23 |
| 15 | Polish: the remaining gaps, leftovers, benchmarks | done | #28 |
| 16 | Pod tools: PVC browser (attach, wide and IMAGE columns dropped by the user) | done | |
| 17 | Xray: a workload's object tree | done (v0.41.0) | |
| 18 | Pulses: a cluster summary dashboard | done | |
| 19 | Helm inspector: a revision's manifest, notes, values and changes (read-only: no rollback or uninstall) | done | |
| 20 | Argo CD and Argo Rollouts: tables, managed resources, explain, refresh/sync/terminate | done | |
| 21 | Plugins, hotkeys, session timeline | not started | |
| 22 | Parity fixes: missing times, recent restarts, kind-aware keys, events order, current namespace, logs notice, workload STATUS | done | |
| 23 | Richer views: grouped explain, command list, describe colours, JSON logs | done | |
| 24 | Metrics columns and startup | done | |

---

## 1. Feature surface we're targeting

From k9s's README and docs, grouped by when we build them:

- **MVP:** `:` command mode with resource names, short names and aliases; `:ctx`, `:ns`
  and `:q`; `/` filter (regex, `!` inverse); live resource tables for any kind,
  including CRDs; header with cluster info; key-hint menu; breadcrumbs; `esc` back.
  Actions: `l` logs, `s` shell, `d` describe, `y` YAML, `e` edit, `ctrl-d` delete,
  and scale/restart on Deployments. Drill-down with `enter`. Number keys switch
  namespaces. `--readonly`.
- **After the MVP:** label filter (`/-l`), fuzzy filter (`/-f`); `:res ns`, `:res /name`
  and `:res app=x` command arguments; `-`, `[`, `]` command history; marks (`space`) and
  bulk delete; `ctrl-k` kill; port-forwards (`shift-f`, `f`); previous logs (`p`); attach (`a`);
  jump to owner (`shift-j`); node cordon/drain; CronJob trigger; rollback; copy name;
  wide columns; faults-only toggle (`ctrl-z`); user aliases, hotkeys, skins and plugins; xray
  (relationship tree); pulses (cluster dashboard); HTTP benchmarks; screen dumps; mouse.
- **Out of scope for now:** popeye (k9s's external cluster linter), node shell, GPU columns,
  and k9s's config file formats. We'll have our own formats. We'll read k9s's files only
  if you want that later.

## 2. Stack

| Concern | Choice | Note |
|---|---|---|
| UI | `ratatui` 0.30, `crossterm` 0.29 (`event-stream`) | Same as kseal |
| API | `kube` 5 (`client`, `config`, `runtime`, `ws`, `rustls-tls`, `ring`, `oidc`, `http-proxy`), `k8s-openapi` 0.29 with **`v1_35`** | rustls keeps release binaries static, like kseal. `v1_35` only sets which typed structs exist. The client still talks to older and newer servers. |
| Async | `tokio` (multi-thread), `futures` | |
| CLI | `clap` 4 (derive, env) | |
| YAML | **`serde-saphyr`, not `serde_yaml`** | ⚠️ Deviation. `serde_yaml` is deprecated and archived upstream (`0.9.34+deprecated`). kseal already uses `serde-saphyr`, so this keeps your crates consistent. |
| Errors | `anyhow` (app), `thiserror` (client layer) | |
| Logging | `tracing`, `tracing-subscriber`, `tracing-appender` | Logs go to a file only, never stdout |
| Text matching | `regex` | |
| Tests | `insta` (screen snapshots from ratatui's `TestBackend`), `tempfile` | |
| Toolchain | edition 2024, MSRV 1.89 (kube 5's) | |

## 3. Architecture

### 3.1 Modules

```
src/
  main.rs            clap CLI, logging init, panic hook, runtime start
  lib.rs             re-exports so integration tests can reach modules
  cli.rs             Args (--context, --namespace, --readonly, --kubeconfig, --log-file, --log-level, --command)
  tui/
    mod.rs           terminal enter/leave, suspend/resume, the event loop
    event.rs         AppEvent enum, the input reader task, the tick task
  app/
    mod.rs           App state + update(event) -> Vec<Effect>   (pure, no I/O)
    keymap.rs        (ViewKind, KeyEvent) -> Action             (pure, tested)
    command.rs       ":" parsing + completion                   (pure, tested)
    view.rs          view stack: Table | Text | Logs | Picker | Dialog
    effect.rs        Effect enum (things the app asks the runtime to do)
  cluster/
    mod.rs           trait Cluster: the only door to Kubernetes
    kube.rs          KubeCluster: the real implementation
    fake.rs          FakeCluster: in-memory, scripted watch events (tests only)
    discovery.rs     API discovery → ResourceRegistry, cached per context
    watch.rs         watcher → row projector → debounced snapshots
    logs.rs, exec.rs, edit.rs, describe.rs
  model/
    registry.rs      ResourceKind { gvk, plural, singular, short_names, namespaced, verbs }, alias index
    row.rs           Row { uid, ns, name, cells: Box<[CompactStr]>, sort keys, created: i64, health }
    columns/         ColumnSet per kind: pod, deploy, rs, sts, ds, svc, node, ns, cm, secret,
                     job, cronjob, ingress, pvc, pv, event, crd, generic (+ CRD printer columns)
    pod_status.rs    kubectl-compatible STATUS/READY/RESTARTS computation
    age.rs           age formatting ("5d3h", "12m"), allocation-free
    filter.rs        regex / inverse filter over rows
    table.rs         TableModel: rows + filtered/sorted index + selection by uid
  ui/
    theme.rs         our own palette (no skins in the MVP)
    header.rs, crumbs.rs, hints.rs, table.rs (custom widget), text.rs, logs.rs, prompt.rs, dialog.rs
```

### 3.2 Event loop and threading

The **UI loop** runs on the main thread inside `runtime.block_on`. It owns the terminal and
`App`, and it never awaits network I/O. Everything comes in on one
`mpsc::UnboundedReceiver<AppEvent>`:

```
AppEvent::Input(crossterm::Event)          ← input task (crossterm EventStream)
AppEvent::Tick                             ← 1 s interval (ages, header clock, spinners)
AppEvent::Snapshot { view_id, TableDelta } ← watch tasks, debounced
AppEvent::Discovery(ResourceRegistry)      ← discovery task
AppEvent::Result(effect_id, Outcome)       ← one-shot effects (yaml, describe, delete, scale, …)
AppEvent::LogLines { view_id, lines }      ← log stream task, batched
```

Each iteration does four things:

1. Wait for one event.
2. Drain everything else already queued, with no wait. A burst becomes one redraw.
3. Call `App::update` for each event. It returns `Vec<Effect>`, and the executor spawns
   those on tokio.
4. Draw once, only if something changed (`App::dirty`).

`App::update` is synchronous and pure, so key handling, command mode and view transitions
can be tested without a terminal or a cluster. This is the Msg/Effect pattern kseal uses.

**Suspend/resume** is needed for shell and `$EDITOR`. The input task is aborted first, so it
stops reading stdin. Then: leave the alternate screen, turn off raw mode, run the child,
re-enter the TUI, restart the input task, and do a full redraw. A guard type restores the
TUI on drop, so an error inside the child path still restores it.

**Panic and exit:** a panic hook calls `leave_tui()` before the previous hook prints, as in
kseal. `q`, `:q` and `ctrl-c` return from the loop normally, and the runtime shuts down
with a timeout so a hung request can't block exit.

### 3.3 One generic resource view for every GVK

There is a single `ResourceView`, parameterized by a `ResourceKind` from the registry. There
are no per-kind view types.

- **Discovery.** At startup and on every context switch, a background task runs API
  discovery. It uses aggregated discovery (k8s ≥ 1.30) and falls back to per-group discovery.
  The result becomes a `ResourceRegistry`: every listable GVK (built-ins, aggregated APIs
  and CRDs) with its plural, singular, short names, scope and verbs. The registry is cached
  on disk per context (`~/.cache/k9s-rs/<context>/discovery.json`, 10-minute TTL), so startup
  and completion are instant. A built-in table of core kinds lets `:po` work before
  discovery finishes.
- **Aliases.** The alias index is built from discovery's short names plus our built-ins
  (`po`, `deploy`/`dp`, `svc`, `ns`, `cm`, `secret`/`sec`, `node`/`no`, `rs`, `sts`, `ds`, `job`,
  `cj`, `ing`, `pvc`, `pv`, `sa`, `ev`, `crd`, …), singulars and plurals. When two groups
  claim a name, the core group wins, and `plural.group` always works (`:certificates.cert-manager.io`).
- **Watching.** A view's watch task runs `kube::runtime::watcher` on `Api<DynamicObject>`
  for the GVK, scoped to the namespace and label selector. It uses `default_backoff()`,
  paged initial lists of 500, and streaming lists where the server supports them.
- **Row projection.** Each object is turned into a compact `Row` *in the watch task*, using
  the kind's `ColumnSet`. Pods get READY / STATUS / RESTARTS / IP / NODE / AGE. A CRD gets its
  `additionalPrinterColumns`, evaluated with a small JSONPath subset. An unknown kind gets
  NAME / AGE. The full JSON is then dropped. With 5k pods we keep about 5k small rows,
  not about 50 MB of objects. YAML, describe and edit do a fresh GET when they open, so
  they never show stale data.
- **Debouncing.** The watch task applies events to its row map and sends a `TableDelta` to
  the UI at most every 100 ms. It sends right away when the initial list completes. A
  rollout that touches 500 pods becomes a handful of UI updates.
- **The table model** (UI side) holds the rows and an index `Vec<u32>` that's filtered and
  then sorted. It's recomputed only when the data, filter or sort changes, never per
  frame. Selection is tracked by uid, so the cursor stays on its row while rows move.
- **Rendering.** A custom table widget writes straight into ratatui's `Buffer`, only for
  the visible window. Each frame takes `&str` from cells that were formatted in advance,
  and ages are formatted into a stack buffer, so a frame allocates nothing per row.
  Column widths are cached and recomputed per delta, not per frame.

### 3.4 The cluster trait

```rust
#[async_trait] // or boxed futures; decided at scaffold
pub trait Cluster: Send + Sync + 'static {
    fn info(&self) -> ClusterInfo; // context, cluster, user, server version
    async fn discover(&self) -> Result<ResourceRegistry>;
    fn watch(&self, kind: &ResourceKind, scope: Scope) -> BoxStream<'static, WatchEvent>;
    async fn get(&self, kind: &ResourceKind, ns: Option<&str>, name: &str) -> Result<DynamicObject>;
    async fn delete(&self, kind: &ResourceKind, ns: Option<&str>, name: &str, opts: DeleteOpts) -> Result<()>;
    async fn replace(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<DynamicObject>;
    async fn scale(&self, kind: &ResourceKind, ns: &str, name: &str, replicas: i32) -> Result<()>;
    async fn restart(&self, kind: &ResourceKind, ns: &str, name: &str) -> Result<()>;
    fn logs(&self, target: LogTarget, opts: LogOpts) -> BoxStream<'static, Result<Bytes>>;
    async fn exec(&self, target: ExecTarget, cmd: Vec<String>) -> Result<AttachedProcess>;
    async fn events_for(&self, uid: &str, ns: Option<&str>) -> Result<Vec<Event>>;
}
```

`FakeCluster` scripts watch events and canned objects, so view tests run in CI with no
cluster. The real `KubeCluster` is covered by the kind-based checks (§5.3).

### 3.5 Actions in the MVP

| Key | Where | What |
|---|---|---|
| `:` | anywhere | Command prompt. `tab`/`→` accepts the completion. Completion lists kinds and aliases, then namespace or context names as the second word. |
| `/` | tables, text, logs | Filter. Regex (case-insensitive) if it compiles, substring otherwise. `!x` inverts. |
| `esc` | | Clear the filter, then pop the view stack |
| `0`–`9` | tables | `0` = all namespaces. `1`–`9` = recently used namespaces, shown in the hint bar. |
| `shift-n/a/s/p` | tables | Sort by name/age/status/namespace. Pressing again reverses the order. |
| `enter` | | ns → pods in it. deploy/sts/ds/rs/job → its pods (by the selector). pod → containers. container → logs. ctx → switch. Other kinds → YAML. |
| `y` / `d` | | YAML / describe, opened fresh in a scrollable text view with `/` search |
| `l` | pod, container | Logs: follow on, tail 200. `t` timestamps, `w` wrap, `f` follow, `g`/`G` top/bottom. Ring buffer of 10k lines. Multi-container pods ask which container. |
| `s` | pod, container | Shell: exec `/bin/sh -c "command -v bash >/dev/null && exec bash \|\| exec sh"` with a TTY, after suspending the TUI |
| `s` | deploy, sts | Scale: number prompt, then confirm |
| `r` | deploy, sts, ds | Restart (`kubectl.kubernetes.io/restartedAt` template annotation, the same one kubectl uses, so the two interoperate), with confirmation |
| `e` | any | Edit: writes YAML to a temp file and opens `$KUBE_EDITOR`/`$EDITOR`/`vi`. Saves with `replace` and the original resourceVersion, so a conflict is caught. On error the editor reopens with the error as a comment, as kubectl does. No change means no write. |
| `ctrl-d` | any | Delete. The dialog names the object and starts on **Cancel**. |
| `:ctx` | | Context picker. Switching rebuilds the client, reruns discovery and restarts the watches. |
| `?` | | Help overlay with the keys for the current view |
| `q`, `ctrl-c`, `:q` | | Quit (`q` only when no prompt is open) |

**Secrets:** the table shows TYPE / DATA (a count) / AGE. YAML and describe show `data` and
`stringData` values as `••••••`. `x` in the Secret YAML view reveals the decoded values,
and only after a confirmation. They're never decoded in logs, tracing output, or edit
temp files beyond what the user opens. Edit is the exception: it has to show the real
base64 to be usable, so the temp file is created with `0600` and deleted right after.

**`--readonly`** (also a per-context setting later): the keymap doesn't bind the write
actions (delete, edit, scale, restart, shell), the hint bar hides them, and the
`KubeCluster` methods return an error as a second line of defense.

**Look:** our own name and palette, not k9s's cyan/orange-on-black. We use the terminal's
default background, a teal accent, amber for warnings, red for failures and dim grey for
completed rows. There's a one-line header strip (`ctx │ cluster │ user │ k8s v1.xx │ k9s-rs vX`),
a framed title with `kind(ns)[count]` and the filter, breadcrumbs, and a bottom hint bar
with the current view's keys.

### 3.6 Files and logging

- Logs: `$XDG_STATE_HOME/k9s-rs/k9s-rs.log` (default `~/.local/state/k9s-rs/`). Override with
  `--log-file`, level with `--log-level`/`K9SRS_LOG`. The default level is `info`, and object
  bodies are never logged.
- Config (post-MVP): `$XDG_CONFIG_HOME/k9s-rs/` (`config.yaml`, `aliases.yaml`, `hotkeys.yaml`,
  `plugins.yaml`, `skins/`). XDG paths are used on macOS too, as most CLI tools do.
- State: per-context recent namespaces and the last view, kept in `$XDG_STATE_HOME/k9s-rs/`.

## 4. Performance budget

- 5,000 pods across 50 namespaces. The first table appears within about 1.5 s of the list
  arriving on kind. Keypress-to-frame stays under 16 ms while 500 pods churn. Steady-state
  CPU is under 2% when idle.
- How we check it: an ignored-by-default test pushes 5k synthetic pods and a burst of 1k
  updates through `FakeCluster` and asserts the update/render timings. On kind, the seed
  script creates 5k pods that stay Pending: a `nodeSelector` no node matches. etcd holds
  them, but kind doesn't run them. Then the pty driver measures the time to the first
  table and the latency of `/` filtering.
- Model benchmarks: `cargo bench --bench table` (criterion, no cluster). Medians from one
  local run on an Apple M4, 24 GB (macOS, release profile):

  | Benchmark | 5k pods | 50k pods |
  |---|---|---|
  | project pods into rows (M24: read from JSON; was 22.1 / 236 ms the same day) | 6.8 ms | 77 ms |
  | sort by name, then back (two re-orders) | 0.94 ms | 15.1 ms |
  | sort by age, then back (two re-orders) | 0.83 ms | 15.4 ms |
  | filter, regex | 0.97 ms | 10.3 ms |
  | filter, fuzzy | 0.72 ms | 9.5 ms |
  | apply 1k updates to a 5k-row table | 0.79 ms | n/a |

  Each sort and filter iteration is two re-orders (the change, then back), so one re-order is
  about half the figure. Projection includes building the `Row`s from `DynamicObject`s.
- Head-to-head against k9s and sofka on the same kind cluster (~1530 pods, 10 trials, the
  method from sofka's published benchmark). Run it with
  `uv run --with pyte --with psutil scripts/bench-tui.py`. Latest:
  [docs/benchmarks/2026-12-11b-k9s-rs-vs-k9s-vs-sofka.md](benchmarks/2026-12-11b-k9s-rs-vs-k9s-vs-sofka.md)
  (v0.39.1); earlier: [2026-12-11](benchmarks/2026-12-11-k9s-rs-vs-k9s-vs-sofka.md) (v0.39.0),
  [2026-12-08](benchmarks/2026-12-08-k9s-rs-vs-k9s-vs-sofka.md) (v0.21.0),
  [2026-12-07](benchmarks/2026-12-07-k9s-rs-vs-k9s-vs-sofka.md) (M24),
  [2026-12-06](benchmarks/2026-12-06-k9s-rs-vs-k9s-vs-sofka.md) (v0.14.1).

  | Median | k9s-rs 12-06 | k9s-rs 12-07 | k9s-rs 12-08 | k9s-rs 12-11 | k9s-rs 12-11b | k9s 12-11b | sofka 12-11b |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | startup to ready | 134 ms | 118 ms | 114 ms | 132 ms | 119 ms | 802 ms | 124 ms |
  | RSS after ready | 45.9 MiB | 45.0 MiB | 45.5 MiB | 46.1 MiB | 46.4 MiB | 159.7 MiB | 63.5 MiB |
  | idle CPU | 0.2% | 0.2% | 0.2% | 0.2% | 0.2% | 5.1% | 0.2% |
  | filter apply / clear | 16 / 10 ms | 16 / 9 ms | 16 / 10 ms | 16 / 10 ms | 15 / 10 ms | 117 / 67 ms | 29 / 27 ms |
  | open StatefulSets | 22 ms | 19 ms | 19 ms | 20 ms | 19 ms | 393 ms | 42 ms |

  M24's startup gain measured alone (M23 and M24 builds alternated, 12 trials each, same
  session): 137 → 120 ms. The 2026-12-08 features cost nothing measurable. The 2026-12-11 run
  (v0.39.0) showed startup at 132 ms (+18 ms vs 12-08), level with sofka; everything else was
  unchanged. The shift was traced to v0.39.0 writing the last-seen version to `state.toml` (with a
  full flush) before the first request: about 6 ms per start, paid on every benchmark launch and
  once per upgrade for users; the rest was session noise (see the benchmark's follow-up). Fixed in
  v0.39.1. The second 2026-12-11 run (v0.39.1) measured 119 ms, but sofka also dropped 12 ms
  between the sessions; a controlled interleaved run of the two releases (15 trials each) gave
  98.8 → 91.0 ms median.

## 5. Engineering

### 5.1 Workflow
- One branch per milestone (or less), PR to `main`, squash merge. `main` is unprotected (like
  kseal) so the release bot can push the version bump and the formula; GitHub doesn't let a
  personal repo exempt the Actions bot from branch rules. Never push to `main` by hand.
- Every merge cuts a release. Label a PR `release:skip` (docs, CI) or `release:minor`/`major`.
- Each PR description has: what changed, the tests added, **what I ran against kind and what
  the screens showed** (pyte screen captures pasted in), and what's still missing.
- README and this file's status table are updated in the same PR as the feature.

### 5.2 Tests (TDD where it pays off)
- Pure unit tests: `pod_status` (Pending, ContainerCreating, Init:1/3, CrashLoopBackOff,
  Completed, Terminating, Evicted, …), `age`, column formatting per kind, `filter`, `keymap`,
  `command` parsing and completion, and `TableModel` sort/filter/selection stability.
- App tests: `App` + `FakeCluster` + `TestBackend`, with screens snapshotted by `insta`
  (drill-down, filter, namespace switch, the delete dialog, the readonly hint bar).
- CI (`.github/workflows/ci.yml`, `pull_request` + `workflow_dispatch` only): `cargo fmt --check`,
  `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, on
  `ubuntu-latest` and `macos-latest`. It's kseal's layout without Windows and Go. A
  `dist plan` job comes with milestone 6.

### 5.3 Against a real cluster
- `scripts/dev-cluster.sh up|down|seed`: one kind cluster, `k9srs-dev`, with **its own
  kubeconfig** (`./.dev/kubeconfig`, gitignored), so `~/.kube/config` is never touched. It
  refuses to touch a cluster it didn't create, like kseal's e2e script. `seed` creates
  namespaces, Deployments, a CrashLoop pod, a Job, a multi-container pod, a Secret, a
  ConfigMap and a CRD with a few instances. `seed --scale 5000` adds the Pending pods.
- Notes from M5: terminal input is read on a thread that polls every 50 ms and can be stopped and
  joined. crossterm's async `EventStream` can't be stopped cleanly: its reader waits for one more
  key after it's dropped, which would steal the first key typed into the editor or shell. The
  shell pumps stdin through its own stoppable thread (libc `poll`), forwards SIGWINCH as resizes,
  and runs `bash` if the image has it, else `sh`. Resuming rebuilds the ratatui `Terminal`
  instead of calling `Terminal::clear`, which asks the terminal for the cursor position (DSR)
  and fails on terminals that don't answer. Read-only is enforced twice: the app refuses the
  keys, and `KubeCluster` refuses every write (`ClusterError::ReadOnly`).
- Notes from M4: a second cluster for `:ctx` is `K9SRS_DEV_CLUSTER=k9srs-b scripts/dev-cluster.sh up`
  (same `.dev/kubeconfig`). A context switch starts over in that context's namespace. Secret
  YAML also masks `kubectl.kubernetes.io/last-applied-configuration`, which holds the values.
  The containers view watches its one pod with a field selector and projects a row per
  container (the feed keeps rows per object).
- Notes from M3 (5,017 pods on kind, release build): `0` → full all-namespaces table in ~300 ms;
  filter keystrokes ~0.2 ms over 5k rows; a 200x60 frame 0.17 ms (`tests/perf.rs`, run with
  `cargo test --release --test perf -- --ignored --nocapture`). When a table is too wide:
  optional (kubectl `-o wide`) columns hide first, then the widest text columns shrink (NAME not
  below 32), then other columns hide, NAME is cut last. `scripts/dev-cluster.sh load 5000`
  creates Pending pods that only live in etcd.
- Notes from M2: discovery is kube's aggregated endpoint (2 requests, 61 kinds in ~17 ms on
  kind), falling back to per-group discovery. The debounce is trailing-edge: the first change
  arms a 100 ms deadline and everything until then goes out as one snapshot. Snapshots are
  `Vec<Arc<Row>>`, so a 5k-row snapshot costs 5k refcount bumps, not 5k row clones.
- Notes from M1: kind's default node image is v1.33.1. If image pulls hang on macOS, Docker
  Desktop's credential helper is waiting on the keychain; `DOCKER_CONFIG=$(mktemp -d)` works
  around it. `K9SRS_TEST_PANIC=1` makes the binary panic after its first frame, to check the
  terminal is restored. Don't edit a shell script while it's running: bash reads it as it goes.
- `scripts/tui_drive.py`: runs the binary in a pty at a given size, sends key sequences,
  waits for text to appear, and prints pyte's screen. It gets its own venv via `uv`
  (`pyte` isn't installed system-wide here). Committed, so every PR can reuse it.

## 6. Milestones

Each one is a PR (or a few), and each ends with its exit criteria checked against kind.

### M1: Scaffold
Cargo project (`k9s-rs` binary), clap CLI, file logging, panic-safe terminal lifecycle, the
event loop skeleton, the `Cluster` trait with `KubeCluster::connect(context)`, and a header
showing context, cluster, user and server version. `q`/`ctrl-c` quit. CI workflow,
`rustfmt.toml`/`clippy.toml` (kseal's style: `max_width = 120`), `scripts/tui_drive.py`,
`scripts/dev-cluster.sh`.
**Exit:** on kind, the header shows the right context and version. A forced panic leaves a
sane terminal (checked with pyte plus `stty -a`). CI is green.

### M2: Discovery, command mode, live generic table
Registry, aliases, disk cache, `:` prompt with completion (including CRDs), generic
NAME/NAMESPACE/AGE table backed by a watcher with the debounced projector, view stack,
crumbs, `esc`.
**Exit:** `:po`, `:deploy`, `:crd`, and `:<a seeded CRD's short name>` all list live on kind.
Scaling a deployment with kubectl updates the table without a refresh.

### M3: Columns, sort, filter, namespaces, performance
Column sets for the core kinds and CRD printer columns, `pod_status`, sort keys, `/` filter,
`0`–`9` namespaces, row coloring by health, and the perf checks from §4.
**Exit:** the numbers in §4 hold with 5k seeded pods.

### M4: Read actions and contexts
YAML (masked Secrets), describe (our own format, with a specialized pods/deploy/node
section, a generic object section, and events), logs view, drill-down
(deploy → pods → containers → logs, and ns → pods), `:ctx`/`:ns`, `?` help.
**Exit:** every read path exercised on kind. Switching between two kind contexts works.

### M5: Write actions, readonly → **MVP**
Delete with a confirmation, edit, scale, restart, shell (suspend/resume, resize), and
`--readonly`.
**Exit:** each action is checked on kind, and after each one the terminal state is verified
with pyte. With `--readonly`, none of the write keys do anything.

### M6: Release pipeline (approved: "install it the same way as kseal")
cargo-dist + Homebrew formula in this repo + `tag-on-merge.yml`, copied from kseal's setup
(labels `release:patch|minor|major|skip`). Targets: macOS arm64/x86_64, Linux x86_64 (gnu,
musl) and arm64 (musl); no Windows (Unix terminal APIs). macOS builds run on `macos-15`:
GitHub retired `macos-14` (kseal's `dist-workspace.toml` still pins it, so kseal's next release
will fail its macOS builds until it's changed the same way).

## After the MVP: M7–M12 (approved 2026-12-03)

Chosen from a gap analysis against k9s and sofka (ideas only: no code, config formats or
visuals are copied). One PR per milestone, each merged PR is a release. Every milestone keeps
the architecture: `App::update -> Vec<Effect>` stays pure, the `Cluster` trait stays the only
door to Kubernetes (with `FakeCluster` for tests), destructive actions confirm (Cancel by
default) and honour `--readonly`. Each one ships unit tests, insta snapshots, and a kind run
through `scripts/tui_drive.py` pasted into its PR. Task-level plans live in
`docs/superpowers/plans/`.

### M7: Trust the screen
Today a table that already has rows goes silently stale when the API server drops, log
streams don't come back, and a kubeconfig without a usable context is a hard error.
- **Watch health.** The feed reports `Live` / `Reconnecting { since, error }` per view: the
  first watcher error after data flips to reconnecting, the next event (or relist) flips back.
  The table title shows `⟳ reconnecting 12s` (amber) and the rows dim while stale; the header
  shows the cluster as unreachable while every view is reconnecting.
- **Logs resume.** A following log stream that ends or fails (pod restart, disconnect) is
  reopened with backoff (1 s → 10 s) from the last line's timestamp (`sinceTime`), dropping
  lines already shown, with a `— reconnected —` marker. It stops when the pod is gone (404).
  Previous logs never resume.
- **Server version** is retried until it answers (5 s), so a cluster that was down at start
  shows its version once it's back.
- **Context picker at startup.** If the kubeconfig has contexts but no current one, or
  `--context` names one that doesn't exist, the TUI opens on the `:ctx` picker (with a flash
  saying why) instead of exiting; a kubeconfig with no contexts keeps the explanatory error.
  `k9s-rs ctx` always opens the picker. A placeholder `Disconnected` cluster stands in until
  one is picked.
- **CLI.** `k9s-rs [RESOURCE]` opens that view (any alias; a CRD name waits for discovery),
  `-A/--all-namespaces` (conflicts with `-n`), `k9s-rs completion <bash|zsh|fish|elvish|powershell>`
  via `clap_complete`.
- **Notes (done, #9):** watches use a capped backoff (1 s → 5 s, jitter, ≤ 10 s; kube's default
  waited up to ~60 s). The header's `unreachable` needs transport failures on every watched view
  (403/404 don't count). Log resume ends for gone/finished pods and terminated containers that
  won't restart. View ids carry over `:ctx` switches. Measured on kind: badge ~3 s after
  `docker stop`, cleared ~10 s after `/readyz`.
- **Exit:** on kind, `docker stop` of the control plane flips the badge within 10 s, `docker
  start` clears it and the pods table and an open log view resume with no keypress (the log
  marker shows, no duplicate lines); a kubeconfig with contexts but no current one opens the
  picker and picking connects; `k9s-rs deploy -A` opens deployments in all namespaces;
  `k9s-rs completion zsh` prints a completion script.

### M8: Triage
- **`ctrl-z` faults-only** on any table: keeps rows whose health is Warn or Error (completed
  pods and finished jobs hide); title shows `[faults]`; composes with `/` filters.
- **`X` explain** (and `:explain`): a deterministic, evidence-based report of why the
  selected object is unhealthy. Pure rules in `model/explain.rs` turn the object, its pods and
  recent events into ranked findings (error > warn > info), each with evidence to jump to:
  - pods: unschedulable (with the scheduler's message), image pull errors, crash loops (last
    exit code / OOMKilled), container config errors (missing Secret/ConfigMap), readiness or
    liveness failures, failing init containers, evicted, stuck terminating;
  - deployments / statefulsets / daemonsets / replicasets: rollout progress (`Progressing`
    false / deadline exceeded, unavailable replicas) plus the findings of their failing pods;
  - jobs and cronjobs: backoff limit reached, failed pods, last scheduled run failed, suspended;
  - PVCs: pending (no StorageClass, provisioning events); nodes: not ready, pressure
    conditions, cordoned;
  - recent `Warning` events (last hour) grouped by reason with counts.
  A healthy object says so. `enter` opens a finding's object (describe), `l` its container's
  logs (previous logs for a crash loop), `E` its events. Gathering (`explain_gather`) runs on
  the `Cluster` trait, which gains `list(kind, namespace, label_selector, field_selector)`.
- **`E` events** for the selected object: a live events table watched with
  `involvedObject.uid=…`.
- **Notes (done, #10):** explain lives in `model/explain.rs` (pure rules), `explain_gather.rs`
  (gathering over `Cluster::list`) and the `Explain` view. Findings sharing a problem across more
  than 3 pods collapse into `<title> (<n> pods)`. Events are gathered per uid (≤ 10 uids) or from
  the namespace list, filtered before conversion. `:explain` works like `X`. The hint bar fits its
  width by priority; `:`, `?`, `q` and `esc` are never dropped.
- **Exit:** on kind, the first finding is right for a crash loop, a bad image, an
  unschedulable pod, and a pending PVC; `ctrl-z` on the 5k-pod load shows only the Pending ones.

### M9: Find things faster
- **`/-l app=web`**: on `enter`, re-watches the view server-side with that label selector
  (ANDed with a drill-down's own selector); `esc` drops it. **`/-f text`**: fuzzy
  (subsequence, case-insensitive) match on names, live.
- **Command arguments** in any order: `:po shop /web app=web,tier!=db` (namespace, filter,
  label selector), `all`/`-A`.
- **History**: `[` / `]` go back / forward through resource commands, `-` toggles the last two.
- **`shift-j` jump to owner**: opens the controller owner's kind, filtered to that object.
- **`c` copy name** to the clipboard (native clipboard, OSC 52 over SSH).
- **Notes (done, #11):** a table rebuild (label filter, namespace keys) goes through one helper that
  carries row filter, faults, sort, label filter, drill and field selectors. History stores the
  resolved namespace, moves only on success, records the start view, and `-` returns to the view
  you were on before (`cd -`). Copy runs the clipboard command off the UI thread (2 s timeout),
  prefers OSC 52 over SSH, and wraps it for tmux.
- **Exit:** each runs on kind; the label filter's watch carries the selector (log line).

### M10: Bulk and node operations
- **Marks**: `space` marks and moves down, `ctrl-space` marks a range, `ctrl-\` clears; a
  marker gutter and `[n marked]` in the title. Bulk `ctrl-d` delete and `ctrl-k` kill (force,
  grace period 0) act on marks, else on the cursor row; the confirmation names the count and
  the first objects. Kill asks too (unlike k9s).
- **Nodes**: `u` cordon/uncordon; `r` drain = cordon + evictions via the Eviction API,
  skipping DaemonSet and static pods, retrying PDB refusals up to 60 s, waiting up to 5 min
  for evicted pods to terminate, and reporting what stayed. The confirmation lists what would be evicted and how many pods use emptyDir.
- **CronJob `t` trigger**: a Job from the jobTemplate, owned by the CronJob, annotated as a
  manual run. **Deployment `ctrl-l` rollback** to the previous ReplicaSet revision.
- All confirmed, all refused in read-only (app and client).
- **Notes (done, #13):** marks are keyed by uid and reset when a table is rebuilt. Bulk deletes run
  concurrently and report `deleted 4 of 5: <first error>`. All of a drain's evictions run
  concurrently, retrying every 2 s until a 60 s deadline, and a 404 counts as evicted. The drain
  dialog also warns about pods that have no controller and lists the first five it will evict.
  The drain lists the node's pods again after cordoning, so pods that arrived since the plan
  are evicted too. Each accepted eviction is followed by a `get` every 2 s until the pod is
  gone (NotFound, or a new uid under the same name, as a StatefulSet recreates it), up to 5 min
  from the start; the progress line adds `waiting for <n> to terminate`, the result is
  `drained <node>: <n> pods gone`, and pods still there at the cap (`, <t> still terminating`)
  make it an error. Rollback writes `spec.template` with a JSON Patch guarded by a `test` on the
  current revision (a rollout that landed meanwhile rejects it), so the server assigns a new
  revision the way `kubectl rollout undo` does; a paused deployment is refused. Plans from a
  context that was switched away from, or that arrive while a dialog is open, are dropped.
  Every delete call has its own 20 s timeout (`<name>: timed out`), so a hung call still ends in
  `deleted 4 of 5: ...`. Deferred: finished pods are left alone during a drain (kubectl deletes
  them), and long CronJob names lose their timestamp suffix.
- **Exit:** on kind (verified with kubectl): 5 marked pods deleted, a kill, a drain and
  uncordon, a trigger, a rollback; read-only blocks every one.

### M11: Port-forwards
- **`shift-f`** on a pod or service: pick a declared port, then a local port (default: the
  same, or +8000 below 1024). Services resolve to a ready pod through the selector and
  `targetPort` (numbers or names).
- Forwards run in the background (a local listener; one API stream per connection) and
  survive navigation; `:pf` lists them (target, local → remote, connections, state) and
  `ctrl-d` stops one. They stop on context switch and exit. The header shows the count.
- Allowed in read-only (nothing in the cluster changes).
- **Notes (done, #14):** a pod that declares no ports (e.g. made by `kubectl create deployment`) asks for
  the remote port. One port skips the picker. Choices and service resolution come from the
  executor; like M10 plans they are dropped after a `:ctx` switch or while a dialog is open. A
  bind failure reopens the local-port input with the error. Errors the pod reports (nothing
  listening on the remote port) set `error: …` in `:pf`; the listener keeps accepting, and the
  next good connection sets it back to `listening`. A deleted pod ends the open connections;
  `:pf` shows the error when the next connection fails. A service forward is pinned to the pod
  it resolved to, and its target names that pod (`svc shop/web → web-abc`). CONNECTIONS counts open
  connections. Opening a stream times out after 20 s.
- **Exit:** on kind, `curl localhost:<port>` reaches nginx through a pod forward and a service
  forward while browsing other views; `:pf` stops one and the port closes.

### M12: Config and safety
- **Config file** `$XDG_CONFIG_HOME/k9s-rs/config.toml` (our own schema): `default_namespace`,
  `default_view`, `readonly`, `skin`, `[aliases]`, per-context sections matched by glob
  (`readonly`, `skin`, `default_namespace`). Remembered namespaces persist per context in
  `$XDG_STATE_HOME/k9s-rs/state.toml`.
- **Per-context read-only**: `--readonly` always wins; otherwise a matching context section
  decides, re-evaluated on every `:ctx` switch (header shows `READONLY`).
- **Guardrails** `[[guardrail]]`: `contexts`, `namespaces`, `resources`, `actions` globs, then
  `deny = true` (with a `reason`) or `confirm = "type-name"` (the dialog wants the object's
  name typed). The strictest matching rule wins; a rule can't weaken a default confirmation.
- **Skins**: our own `dark`, `light` and `high-contrast` palettes; `auto` (default) asks the
  terminal for its background (OSC 11, until the DA1 reply) and falls back to `dark`. `:skin name`
  switches live.
- **Notes (done, #15):** an unknown key is a warning (flashed once at startup), an unknown guardrail action or
  skin is a startup error; a value of the wrong type names its section. Settings for a
  context and its `ConnectOpts` come from one `connect_opts` (used at startup and by the `:ctx`
  connector), so `KubeCluster` gets the same read-only value the app shows. Each `:ctx` is
  numbered; the executor adopts a connect's cluster only if it is the newest switch, in the
  same step as the app hears `ContextSwitched`, and drops older answers; an edit or shell
  asked for earlier in the same batch of events is dropped with the old cluster. With neither `HOME`
  nor the XDG variable set, no config is read and no state kept (never a relative path).
  Aliases expand to full command lines and extra arguments are appended; one shadowing a
  built-in is warned about and ignored. Remembered namespaces are the hint-bar list plus the
  last namespace, saved atomically. Guardrails run after read-only and before any dialog;
  every matching rule applies and deny beats type-name; a `delete` rule also covers kill and
  a `cordon` rule drain; `resources` match any name of the kind (plural, singular, kind,
  short names, ours like `dp`/`sec`, group-qualified), ignoring case; a namespace object is matched by its own name; bulk
  type-name asks for the count. Skins: `auto` sends OSC 11 and a device-attributes (DA1)
  query in raw mode and reads until the DA1 reply (at most 1 s), so a late reply is never
  echoed or read as keys; an OSC 11 answer before DA1 counts, however late. Skipped for
  `TERM=dumb` and `TERM=linux`; `poll` is retried on EINTR.
- **Exit:** on kind, a `*prod*`-style rule blocks delete on a matching context while another
  context still deletes; a per-context read-only follows `:ctx`; aliases work; the light skin
  renders.

## Next: M13–M21 (requested 2026-12-05; M16–M21 scopes are proposals until approved)

Same rules as M7–M12: one PR per milestone, each merged PR is a release; `App::update` stays
pure, the `Cluster` trait is the only door to Kubernetes, every change to the cluster asks
first (Cancel by default), honours `--readonly` and the guardrails; ideas only from k9s and
other tools, never their code, config formats or visuals. Each milestone ships tests,
snapshots and a kind run pasted into its PR.

### M13: UI/UX pass (picked first, 2026-12-05)
- **Research:** what k9s and sofka (github.com/nklmilojevic/sofka) do well in UI and UX:
  layout and information density, header and breadcrumbs, how keys are discovered (hints,
  help, menus), feedback (flashes, progress, errors), navigation and focus, colour and
  emphasis, empty, loading and error states, consistency between views. Ideas only, never
  their code, config formats or visuals.
- **Audit:** the same list against k9s-rs today, from real screens (snapshots and a kind
  run), at 80x24, 120x36 and wide terminals.
- **Gap table:** idea | k9s | sofka | k9s-rs today | user value | effort, then a short list
  of improvements approved before building, each with before/after screens.
- **Exit:** the approved improvements are built, every changed screen has a snapshot, and
  the PR shows before/after captures from kind.
- **Notes (done, #19):** all ten approved items. The frame has a breadcrumb line that is never
  hidden and a flash line (✓ ! ✗) only while a flash shows; a per-context `badge`; the terminal
  title follows `k9s-rs: ctx/ns` and is restored on exit and around shell/edit; `ctrl-e` compact,
  `F` fullscreen in documents. `?` opens at the current view's keys, `/` searches, `]`/`[` jump.
  `<^z> faults` is always on the hint bar. The cursor keeps health colours (a tint; high-contrast
  uses bold + underline); rows that appear or change STATUS/READY/RESTARTS are highlighted 3 s,
  never on a relist. Drain and bulk actions show a live spinner line; results from a context you
  left are prefixed `[ctx]`. Tables say `loading …`, `no pods in shop` / `no pods for
  deployment/web`, or `no access: …` with the server's reason (no reconnecting badge). Wide
  tables scroll with `←`/`→` (NAME pinned, `‹ ›` in the title; optional columns hidden to fit
  count as hidden). Logs: scrolling up pauses with `paused · G to follow +N new`, `0`–`5` pick a
  time window, `!` keeps warnings and errors. The header cuts a long context from the left so
  the cluster end and `ns` stay visible. Deferred: flash expiry still reads the clock in the
  executor-free path; `shift-→` then `←` before a redraw; wide-character cuts in a few places.

### M14: Header redesign
- The header becomes two zones: where you are (a coloured context pill with a TAG and a short
  alias, and the namespace) on the left, the state (connection, `READONLY`, `pf`, k8s version)
  on the right. Production is unmistakable by colour and by the word `PROD`; the `:ctx`
  picker shows each context's pill before its full name. Spec:
  [docs/superpowers/specs/2026-12-05-header-design.md](superpowers/specs/2026-12-05-header-design.md);
  plan: [docs/superpowers/plans/2026-12-05-header.md](superpowers/plans/2026-12-05-header.md).
- **Follow-ups (done):** #24 the `:ctx` picker (current-context `●` that never scrolls away,
  small PROD/STG chips, no repeated names, NAMESPACE and CLUSTER columns). #25 `:config`: shows
  the settings in effect and where each comes from, and `e` edits the file in `$EDITOR`. Edits
  are checked before they replace the file, apply without a restart, and a read-only change is
  applied to the live client in place (no reconnect); `--readonly` still wins.
- **Later (2026-12-11):** context badges dropped (the guessed `PROD`/`STAGING` TAG, the
  environment colours, `badge` and `badge_color`): the pill is one neutral colour for every
  context and the `:ctx` aliases line up; old keys are ignored and `:config` says so. Spec:
  [docs/superpowers/specs/2026-12-11-drop-badges-design.md](superpowers/specs/2026-12-11-drop-badges-design.md).

### M15: Polish
- **Drain removes finished pods** (Succeeded/Failed) as kubectl does; the dialog counts them.
  *(done early, #21: deleted, not evicted, and waited for like the rest; DaemonSet and static
  pods stay skipped even when finished; the summary says `(<m> finished removed)`.)*
- **Trigger names keep their suffix**: the CronJob part is cut so `-manual-<unix seconds>`
  always fits in 63 characters.
- **Port-forward half-close**: when a client stops sending, keep reading the pod's reply
  until the pod closes (or a timeout) instead of closing the whole stream.
- **Skin detection on silent terminals**: stop waiting soon when nothing at all comes back,
  without letting a slow reply leak into the keys. *(dropped, for safety: a shorter wait lets
  a slow SSH reply leak into the keys. The 1 s cap stays; set `skin` explicitly to skip
  detection.)*
- **Two instances**: saving remembered namespaces re-reads the state file and changes only
  this context's entry, under a lock file, so two copies don't overwrite each other.
- **Benchmarks**: `cargo bench` for row projection, sorting and filtering at 5k and 50k pods,
  with the numbers recorded in PLAN §4.
- Notes from M15: the half-close timeout is an idle timeout (every pod chunk restarts the 30 s,
  so a long reply is never cut; a client that closes fully shows in `:pf` for up to 30 s).
  The state file is merged per context under `state.toml.lock` (stale after 5 s, also when
  dated in the future), an unparsable file goes to `state.toml.bak`, and quitting restores the
  terminal before the bounded (2 s) save flush. A failed config edit is kept until the user
  deletes it (`:config` shows `kept edit:`); no successful save removes it. The key grid shows
  `X explain` / `p prev logs` on a restarted pod or container. Light-skin pills are checked
  for contrast. Job names keep the `-manual-<seconds>` suffix. Silent-terminal fast start
  dropped (see above).

### M16: Pod tools
- Done: the PVC browser. Spec: `docs/superpowers/specs/2026-12-13-pvc-browser-design.md`;
  plan: `docs/superpowers/plans/2026-12-13-pvc-browser.md`. Attach, wide columns and the
  IMAGE column were dropped (below).
- Notes (done): `b` on a PVC plans first (reads the claim and its namespace's pods: RWO in
  use pins the node, RWOP in use and unbound claims are refused), then confirms, then
  creates a restricted, read-only helper pod named `k9s-rs-browse-<pvc>-<5 random>`, waits up
  to 60 s for it to run (`esc` cancels; image pull errors and failed pods end it at once;
  a timeout names the pod's last waiting reason, its scheduling message or its last
  Warning event), opens `cd /data && df -h . && exec sh` in it with the shell executor
  (`Cluster::shell` now takes the command), and deletes it on every way out: shell exit,
  cancel, failure, a context switch, a dropped takeover, quit (2 s, all at once; a create
  still in flight is retried), a failed resume and SIGTERM/SIGHUP, also with the context
  turned read-only (`Cluster::delete_helper`). A 1 s grace period makes the delete quick.
  The pod's own `activeDeadlineSeconds: 3600` is the backstop if k9s-rs is killed.
  Guardrail action `browse`, matched on the PVC. Config `pvc_browser_image` (default
  `busybox:1.36`) and `pvc_browser_root`.
- **Attach** (`a`) to a running container's main process (stdin/tty when the container has
  them), detach with a key that is never sent to the container; a guarded action like shell.
- Dropped by the user (2026-12-13): attach (same as shell for them); wide columns and an
  IMAGE column (not needed; spec `docs/superpowers/specs/2026-12-13-image-column-design.md`).
- **Wide columns** (`ctrl-w`): the extra columns `kubectl get -o wide` shows (node, IPs,
  nominated node, images, selectors), per kind; remembered per view.
- **PVC browser** (`b` on a PVC): starts a small helper pod in the PVC's namespace that
  mounts the claim read-only, opens a shell in it, and deletes the pod on exit. It creates
  a pod, so it confirms, is refused in read-only and goes through guardrails (new action
  `browse`).

### M17: Xray
- Done. Spec: `docs/superpowers/specs/2026-12-12-xray-design.md`; plan:
  `docs/superpowers/plans/2026-12-12-xray.md`.
- `:xray <kind> [ns]` (and `x` on a workload row): a tree of what an object owns and uses:
  Deployment → ReplicaSets → Pods → containers, plus the Services that select it and the
  ConfigMaps, Secrets (names only, never values), PVCs and ServiceAccounts its pods use.
- Each node shows health with the table colours; `enter` opens the object, `X` explains it,
  the usual keys act on it. Collapse/expand, faults-only.
- Notes (done): two ways: down from workloads, pods, Services and Argo CD apps (ReplicaSets
  with the `h` roles, a canary Service under its ReplicaSet), up ("used by") from Secrets,
  ConfigMaps, PVCs and ServiceAccounts, scanning workload templates so a Deployment scaled to
  0 still counts. A pure model (`model/xray.rs`) builds the trees from a bag of lists that
  `xray_gather.rs` fetches (one per kind per namespace, 16 at a time, 5 s each; a refused list
  is a note above the tree). Secrets are listed by name only (`Cluster::list_metadata`). Child
  apps are fetched on `space`; folds survive `r`. No write keys in the tree.

### M18: Pulses
- Done. Spec: `docs/superpowers/specs/2026-12-13-pulses-design.md`; plan:
  `docs/superpowers/plans/2026-12-13-pulses.md`.
- `:pulses`: one screen for the current context: per kind counts with ready/failing, node
  readiness, pods by phase, restarts in the last hour, recent Warning events, and CPU/memory
  from metrics-server when it is installed (says so when it isn't). Updates live from the
  existing watches; `enter` on a tile opens that view filtered to the faults.
- Notes (done): `:pulses` / `:pulse`, pushed on top (`esc` returns), `pulses(<ns>|all)`.
  A pure model (`model/pulses.rs`) counts each tile's rows by the tables' `Health` plus the
  kind's breakdown, makes the headline (worst first; forbidden and loading tiles left out)
  and folds Warning events by reason, namespace and object (summing their counts).
  `app/pulses.rs` gives each tile and the events its own watch id (events with
  `type=Warning`), routes rows, columns, health and the nodes' usage to them, and stops every
  one on `esc`, another `:` command or a context switch (which reopens Pulses on the new
  context). `ui/pulses.rs` wraps tiles by width (24 columns at least; up and down move by
  the tiles drawn in a row), sizes each row of tiles by what it has to show, and cuts
  warnings with `…`. `enter` on a warning opens its object's table filtered to `^name$`.
  5k pods + 1k warnings: 0.43 ms a 200x60 frame in release (`tests/perf.rs`).

### M19: Helm inspector
- Done, read-only. `:helm [ns]` lists releases (read from Helm's release Secrets, and
  ConfigMaps, decoded locally): name, chart, version, app version, status, revision, updated;
  `enter` shows the history.
- On a revision: `m` the manifest (Secret values masked), `n` the notes, `v` the values
  (user-supplied, `a` computed), `D` what changed from the previous revision (or the two marked
  with `space`). String values masked until `x` (numbers, booleans and image references shown
  since v0.43; asks first; leaving the view masks again); `r`
  reads the record again. The record is read (one get, 5 s) when the view opens and kept only
  while it is open; never logged.
- Not done, by decision: rollback and uninstall (changes; use `helm`).

### M20: Argo CD and Argo Rollouts
- Done. Recognised per kind, when `applications.argoproj.io` / `rollouts.argoproj.io` is served;
  read from the Kubernetes objects only (no Argo CD API, no git). Flux is not part of M20.
- Applications table (sync, health, revision, auto-sync, last sync, message); `enter` lists the
  managed resources; Rollouts table with pods and logs.
- Explain on Applications (failed sync and the rejected resource, comparison error, out-of-sync
  resources, a degraded resource down to the pod, an app-of-apps' children) and on Rollouts
  (paused step, aborted update with the failed analysis metric and its job's output).
- Actions: `r` refresh, `R` hard refresh, `s` sync, `t` terminate. Confirmed, checked again at
  the patch, read-only refused, guardrails (actions `refresh`, `sync`, `terminate`). Backed by
  `Cluster::patch_merge`. `scale`, `restart`, `rollback` on a Rollout are refused for now.
- Dev cluster: `scripts/dev-cluster.sh argo` (Argo CD v2.13.2, Argo Rollouts v1.7.2, healthy
  and broken Applications and Rollouts). Spec: `docs/superpowers/specs/2026-12-10-argocd-design.md`.
- Follow-up: Flux (Kustomizations, HelmReleases, sources; reconcile, suspend, resume), and
  Rollout actions (promote, abort, retry).

### M21: Plugins, hotkeys, session timeline
- **Plugins** in our own config schema (`[[plugin]]`: key, scopes (kinds), command, args with
  placeholders for name, namespace, context, kind; `background` or take over the terminal;
  `confirm`; `readonly_ok`). Not k9s's plugin format. A plugin that may change things is
  refused in read-only unless marked `readonly_ok`.
- **Hotkeys** (`[hotkeys]`): a key opens a command, e.g. `shift-1 = "pods kube-system"`.
- **Session timeline** (`:timeline`): every change this session made or tried (what, where,
  when, result), and every view opened; kept in memory, optionally appended to a file.

### M22: Parity fixes
- Missing times show `<none>`, a recent restart shows in RESTARTS (`7 (4s ago)`) and in the
  Warn colour, keys and the key grid follow the kind, events sort newest first, the current
  namespace is clear, logs say when they have nothing, and workloads get a STATUS column.
  Spec: `docs/superpowers/specs/2026-12-07-parity-design.md` (M22).

### M23: Richer views
- Explain: a headline, findings grouped (containers, scheduling, owner/rollout, volumes,
  other) with a count in the title, and the last hour's Warning events as recent evidence
  (`enter` opens their events).
- The `:` prompt lists up to 10 ranked kinds, aliases, commands and recent lines; describe
  is coloured by field and state; `J` pretty-prints JSON logs. Spec:
  `docs/superpowers/specs/2026-12-07-parity-design.md` (M23).

### M24: Metrics columns and startup
- Done. CPU/MEM columns for pods, plus %CPU/%MEM for nodes, when `metrics.k8s.io` is served:
  - polled every 15 s for the table on screen;
  - hidden without metrics, and picked up within 60 s if metrics-server is installed later;
  - sortable with `C`/`M`.
- Startup: the kubeconfig is read while the terminal answers, and credential plugins still run
  after, in normal mode. The LIST reads one page ahead. Together: 137 → 120 ms on 1530 pods.
- Pod rows are built straight from JSON: 5k 22.1 → 6.8 ms, 50k 236 → 77 ms.
- The dev cluster installs metrics-server. Spec: `docs/superpowers/specs/2026-12-07-parity-design.md` (M24).
- Follow-up: a `:ctx` switch inside the TUI runs exec credential plugins (e.g. `aws eks
  get-token` with an expired SSO session) while the TUI holds the terminal. Suspend the TUI
  around it, as for the editor.

## 7. Decisions (resolved 2026-12-02)

1. **Binary name:** `k9s-rs`.
2. **Shell:** native kube `ws` exec, so `kubectl` isn't needed. Fall back to `kubectl exec -it` only if resize proves flaky.
3. **Describe:** native, in our own format.
4. **YAML crate:** `serde-saphyr` (§2).
5. **Checkout:** `~/orca/k9s-rs`.
6. **Scaffold and releases:** everything goes through PRs. `main` was protected at first;
   for the release bot it's now unprotected, as kseal's is (your call, 2026-12-02).
