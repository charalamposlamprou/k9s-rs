# "Managed by Argo CD" and `:can-i`

Status: design (small project), approved by the user on 2026-12-12 ("yes proceed"). Both
come from the 2026-12-12 feature comparison (gaps 1 and 5).

## Why

The user runs Argo CD with self-heal on every app (home) and works read-only on prod EKS
(work). Hand changes to Argo-managed objects are silently undone, so k9s-rs should say so
before and when it matters; and on locked-down clusters the user wants to know what they're
allowed to do before trying.

## Goals

1. **Managed by Argo CD.** An object is managed by app X when its tracking label
   (`app.kubernetes.io/instance`, Argo CD's default) or tracking annotation
   (`argocd.argoproj.io/tracking-id`, `X:group/Kind:ns/name`) names X **and** an Application
   named X exists and lists this object (group, kind, namespace, name) in `status.resources`.
   A label alone (Helm sets the same label) is never enough.
   - **Explain** on such an object adds an info line that doesn't count:
     `managed by Argo CD app <X> (self-heal on): changes made here are undone within seconds`
     or `(self-heal off): changes here make <X> OutOfSync until the next sync`; `enter` on it
     opens the app's resources view.
   - **Confirmations** for edit, scale, restart, set image, rollback and delete on such an
     object add one line before the question: self-heal on → `Argo CD (self-heal) will undo
     this.`; delete with self-heal on → `Argo CD will recreate it.`; self-heal off → `This makes
     Argo CD app <X> OutOfSync.` Warn only: the dialog still starts on Cancel; nothing is
     blocked.
2. **`:can-i`** opens a table for the current resource type and namespace (or cluster scope):
   rows for `get list watch create update patch delete` and, where they apply to that type,
   `pods/exec pods/log pods/portforward pods/eviction <workload>/scale rollouts/status`;
   columns VERB, RESOURCE, ALLOWED (`yes`/`no`), REASON (the server's, when given).
   `:can-i <verb> <resource> [<namespace>|all]` answers in one message line
   (`yes: you can delete pods in shop` / `no: you can't …`).

## Non-goals

- Blocking or gating actions on permissions or Argo management (warnings only).
- Other GitOps tools (Flux) in this change.
- Impersonation (`--as`) or checking other users.

## Anti-goals

- Never claim "managed by Argo CD" from the label alone.
- No standing watch added; no extra fetch on ordinary navigation.
- `:can-i` only sends `SelfSubjectAccessReview` (read-only by nature; works with `--readonly`).

## Approaches

- **Chosen: look the app up on demand** — when explain runs or a change dialog opens on an
  object with a tracking label/annotation, one list of Applications named X (all namespaces,
  field selector on the name), 1 s bound; no Argo CD installed → nothing fetched.
- Rejected: a standing Applications watch for every session (cost when nobody needs it).
- Rejected: label only (false positives from Helm).

## Decided (my calls)

1. The confirmation lookup runs before the dialog opens, bounded at 1 s; on timeout or error
   the dialog opens without the Argo line (never delays more than 1 s, never blocks).
2. Pods are never "managed" themselves (they're not in `status.resources`), so killing a pod of
   an Argo app shows no Argo line.
3. Apps on another cluster (`remote_cluster`) never match.
4. `:can-i` sends at most ~14 reviews in parallel, 2 s each; a review that fails shows
   `unknown` with the error as REASON.

## Left to the builder

Where the lookup lives (model function taking the object + candidate Applications), how
`:can-i` resolves `<resource>` (registry lookup like `:` resource commands), the view type
(table or document), key grid/help/README text.
