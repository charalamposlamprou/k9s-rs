# M16 PVC browser Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `b` on a PVC asks, starts a read-only helper pod mounting it, opens a shell in it, and deletes the pod when you leave.

**Architecture:** A pure model (`src/model/pvc_browse.rs`) decides placement and builds the helper Pod. The app adds the key, confirm, guards and config, and emits `Effect::BrowsePvc`; the executor (`src/tui`) creates the pod, waits for Running, runs the existing shell, and deletes the pod on every exit path.

**Tech Stack:** Rust, ratatui, kube-rs (`Cluster::create`, `delete`, list), the existing `suspend::shell`, FakeCluster, insta.

**Spec:** docs/superpowers/specs/2026-12-13-pvc-browser-design.md

## Global Constraints

- Key `b` on a PVC row; mount `/data` read-only (both `persistentVolumeClaim.readOnly` and `volumeMounts.readOnly`); shell command `cd /data && df -h . && exec sh`.
- Confirm text: `Browse PVC <ns>/<pvc>? Starts pod <name> on <node | any node> with image <image>[ as root], volume read-only; deleted when you leave.`; Cancel default.
- Refused by `--readonly`, read-only context, guardrail action `browse`.
- Placement: not Bound → refuse `<pvc> is <phase>, nothing to browse`; RWOP in use → refuse `<pvc> is ReadWriteOncePod and in use by pod <pod>`; RWO (no RWX/ROX) in use → `nodeName` of the using pod; otherwise none.
- Pod: name `k9s-rs-browse-<pvc cut>-<5 [a-z0-9]>` ≤ 63; labels `app.kubernetes.io/managed-by=k9s-rs`, `k9s-rs.io/browse=<pvc cut to 63>`; `restartPolicy: Never`; `activeDeadlineSeconds: 3600`; `terminationGracePeriodSeconds: 1`; command `sleep 3600`; `automountServiceAccountToken: false`; container `browse`, `stdin`/`tty` true; restricted security context (`runAsNonRoot: true`, `runAsUser: 65534`, `runAsGroup: 65534`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, `seccompProfile.type: RuntimeDefault`, `readOnlyRootFilesystem: true`), no `fsGroup`; requests `cpu: 10m`, `memory: 16Mi`, limits `memory: 64Mi`. Root mode: `runAsUser: 0`, no `runAsNonRoot`, the rest kept.
- Config: `pvc_browser_image = "busybox:1.36"`, `pvc_browser_root = false`, top level and per `[[context]]`, in `:config` with source; TEMPLATE re-pinned with the previous one in PAST_HELP (as done for `helm_values`).
- Waiting: ≤ 60 s for Running; status `browse: starting <pod>… <n>s`; `esc` cancels; failure flash = waiting reason/message, API error, or last Warning event; pod deleted.
- Cleanup: delete on shell exit (flash `✓ browse: helper pod deleted`), cancel, failure, and quit (best effort, 2 s).
- Logs name pod/PVC only. `src/model` imports nothing from `app`. Full gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.

## Review Focus

1. Every exit path deletes the helper pod: shell exit, `esc` during start, start failure, timeout, k9s-rs quit while the shell or start is in progress, terminal resize/suspend errors in the shell.
2. A namespace with Pod Security "restricted" accepts the default pod (no field it would reject).
3. The volume can't be written: `touch /data/x` fails in the shell; no `fsGroup` anywhere.
4. A guardrail matching only the namespace or only some contexts refuses `browse` exactly as it refuses `shell`.
5. A PVC whose name is 63 chars still yields a valid pod name and label value.

---

### Task 1: Placement and the helper pod (model)

**Files:** create `src/model/pvc_browse.rs` (+ `pvc_browse/tests.rs`), register in `src/model/mod.rs`.

**Interfaces (Produces):**
- `pub enum Placement { Any, Node(String) }`
- `pub fn placement(pvc: &PersistentVolumeClaim, pods: &[Pod]) -> Result<Placement, String>` — refusal texts per Global Constraints; a pod uses the claim when a volume's `persistentVolumeClaim.claimName` equals it and its phase isn't Succeeded/Failed.
- `pub struct HelperSpec { pub namespace: String, pub pvc: String, pub image: String, pub root: bool, pub placement: Placement, pub suffix: String }`
- `pub fn helper_pod(spec: &HelperSpec) -> Pod` and `pub fn helper_name(pvc: &str, suffix: &str) -> String`.
- `pub const SHELL: &str = "cd /data && df -h . && exec sh";`

- [ ] Step 1: failing tests: each placement case (unbound, RWOP in use, RWO in use → node, RWO unused → Any, RWX in use → Any, finished pods ignored); manifest fields exactly as Global Constraints (both read-only flags, no fsGroup, restricted context, root variant, deadline, labels); 63-char PVC name → valid name ≤ 63 and label ≤ 63 (RF 5).
- [ ] Step 2: RED; implement; full gate.
- [ ] Step 3: commit `PVC browser: where the helper runs and what it is (model)`.

### Task 2: Key, confirm, guards, config

**Files:** `src/app/mod.rs`, `src/app/keymap.rs`, `src/app/tests.rs`, `src/config.rs` (keys, `GuardAction::Browse = "browse"`, TEMPLATE + PAST_HELP + pin), `src/app/config_view.rs`, `src/ui/help.rs`, snapshots.

**Interfaces:** Consumes Task 1. Produces `Effect::PreparePvcBrowse { namespace: String, pvc: String }`, `AppEvent::PvcBrowsePlan { namespace, pvc, placement: Result<Placement, String>, name: String }`, and `Effect::BrowsePvc { namespace, pvc, image: String, root: bool, placement: Placement, name: String }`.

- [ ] Step 1: failing tests: `b` on a PVC row emits `Effect::PreparePvcBrowse { namespace, pvc }`; the executor lists pods and answers `AppEvent::PvcBrowsePlan { namespace, pvc, placement: Result<Placement, String>, name }`; the app then opens the confirm with the exact text (node known), or flashes the refusal; confirm → `Effect::BrowsePvc` with `placement` and `name` added to its fields; `--readonly`, read-only context, guardrail `browse` refuse before any effect (RF 4: namespace-only and context-only guardrails); `b` on non-PVC rows does nothing; config parse of both keys (top level, per context, wrong types error naming the section), `:config` rows with source; help line `b  browse the volume (read-only helper pod)` in the PVC section; key grid shows `b` on PVCs only.
- [ ] Step 2: RED; implement; full gate.
- [ ] Step 3: commit `PVC browser: b, its confirm, guards and config`.

### Task 3: Run it: create, wait, shell, delete

**Files:** `src/tui/mod.rs`, `src/tui/suspend.rs` (or a new `src/tui/browse.rs`), `src/cluster/fake.rs` if needed, README (PVC browser section; guardrail actions list; config keys; `kubectl cp` tip), `docs/PLAN.md` (M16 → done: PVC browser; attach/wide/IMAGE dropped), tests.

**Interfaces:** Consumes Task 2's effects/events and Task 1's `placement`, `helper_pod`, `SHELL`.

- [ ] Step 1: failing tests (FakeCluster): `PreparePvcBrowse` lists pods and answers the plan; `BrowsePvc` creates exactly the Task 1 pod; waits for Running (fake transitions), status line text; timeout at 60 s → flash with reason + delete; image-pull waiting reason surfaced; create rejected (403/admission message) surfaced, nothing to delete; `esc` during start → delete; shell exit → delete + flash; quit with a live helper → delete attempted (RF 1); no write anywhere else.
- [ ] Step 2: RED; implement; full gate.
- [ ] Step 3: verify on the dev cluster (`DOCKER_CONFIG=$(mktemp -d) scripts/dev-cluster.sh up`, `KUBECONFIG=.dev/kubeconfig`): a namespace labelled `pod-security.kubernetes.io/enforce=restricted` with a StatefulSet (1 replica, RWO PVC, writes a file) → `b` on its PVC: helper lands on the same node, `df` shown, the file readable, `touch /data/x` fails (RF 2, 3); exit → pod gone; `--readonly` refuses; take the cluster down. Screens in the scratchpad.
- [ ] Step 4: commit `PVC browser: start the helper, open its shell, clean up`.

---

Ship (controller): whole-branch review, PR with `## What's new` + `release:minor`, merge on green, release + formula.
