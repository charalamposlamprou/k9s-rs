# M16 PVC browser

Status: design (small project). The user picked M16's PVC browser on 2026-12-13 and said "dive
in", so the calls below are the builder's (marked *call*); PLAN.md §M16 is the scope.

## Why

To look at what's on a volume (did the app write it, a log or config file, how full it is)
without writing a pod manifest by hand. k9s-rs is read-only by default in spirit; this is the
one feature that creates an object, so it is guarded like a write action.

## Goals

1. **`b` on a PVC row** (in `:pvc`, and on a PVC in Xray / an app's resources if those offer row
   keys for PVCs) asks, then starts a helper pod in the PVC's namespace that mounts the claim
   **read-only** at `/data` (*call*), and opens a shell in it in the terminal (like `s`), started
   with `cd /data && df -h . && exec sh` so it shows how full the volume is first. Leaving the
   shell deletes the pod (no wait) and returns to the table with a flash
   `✓ browse: helper pod deleted`.
2. **Confirm** (as other guarded actions): `Browse PVC shop/data-0? Starts pod <name> on
   <node | any node> with image <image>, volume read-only; deleted when you leave.` Cancel is
   the default.
3. **Refused** by `--readonly`, a read-only context, and guardrails with the new action
   `browse` (in `[[guardrail]] actions`, the config template comment, `:config`).
4. **Placement:** the PVC's pods are listed (pods in the namespace whose volumes reference the
   claim and aren't finished).
   - None using it → no node constraint.
   - Used, access modes include `ReadWriteOncePod` → refused: `data-0 is ReadWriteOncePod and
     in use by pod web-0`.
   - Used, `ReadWriteOnce` (no RWX/ROX) → the helper gets `nodeName` = the node of the pod
     using it (RWO allows pods on the same node).
   - `ReadWriteMany` / `ReadOnlyMany` → no constraint.
   - A PVC not `Bound` → refused: `data-0 is Pending, nothing to browse`.
5. **The helper pod** (*calls*): name `k9s-rs-browse-<pvc, cut to fit 63>-<5 random [a-z0-9]>`;
   labels `app.kubernetes.io/managed-by=k9s-rs`, `k9s-rs.io/browse=<pvc>` (cut to 63);
   `restartPolicy: Never`; `activeDeadlineSeconds: 3600` and command `sleep 3600` (a backstop
   if k9s-rs dies); `terminationGracePeriodSeconds: 1` (`sleep` ignores SIGTERM); `automountServiceAccountToken: false`; one container `browse` with image
   from config, `stdin`/`tty` true; volume `persistentVolumeClaim.readOnly: true` and
   `volumeMounts.readOnly: true`; security context passing Pod Security "restricted":
   `runAsNonRoot: true`, `runAsUser: 65534`, `runAsGroup: 65534`,
   `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`,
   `seccompProfile.type: RuntimeDefault`, `readOnlyRootFilesystem: true`; **no `fsGroup`**
   (it can change ownership on the volume). Resources: requests `cpu: 10m`, `memory: 16Mi`,
   limits `memory: 64Mi`.
6. **Config** (top level and per `[[context]]`, shown in `:config` with source):
   `pvc_browser_image = "busybox:1.36"` (default) and `pvc_browser_root = false`; when true,
   the pod runs as user 0 without `runAsNonRoot` (still read-only, no privilege escalation,
   caps dropped) and the confirm says `as root`.
7. **Waiting:** up to 60 s for the pod to be Running, with a status line
   `browse: starting <pod>… 12s`; `esc` cancels (pod deleted). If it fails (image pull error,
   rejected by admission, unschedulable, timeout), the flash says why in one line (the pod's
   waiting reason/message, the API error, or the last Warning event) and the pod is deleted.
8. **Cleanup:** the pod is deleted when the shell exits, when the start is cancelled or fails,
   and when k9s-rs quits with one still running (best effort, 2 s). Nothing else is left.

## Non-goals

- No file list UI, no copy out (`kubectl cp` from the helper works while the shell is open; the
  README says so), no writing to the volume, no browsing a volume of a pod directly.

## Anti-goals

- Never mounts read-write; never sets `fsGroup`; never leaves a pod behind on the normal paths.
- Never runs without the confirm; never in read-only.
- Logs (file) name the pod and PVC, never file contents.

## Approaches

- **Chosen:** a short-lived helper pod with a read-only mount and an interactive shell (reuses
  the existing shell executor).
- Rejected: exec into a pod already mounting the volume (writable mount, app's image may have
  no shell, touches a live workload); an ephemeral debug container (needs the target pod, can't
  mount a PVC that isn't in it).

## Left to the builder

The random suffix source, the exact status-line wording beyond the above, the order of
checks, which other views offer `b`, tests (FakeCluster: manifest fields; placement for each
access mode; refusals; readonly/guardrail; config parse and `:config`; delete on every exit
path), a verification on the dev cluster (a StatefulSet with a PVC; browse while in use; RWO
same-node placement; read-only check `touch /data/x` fails).
