# A kubeconfig without contexts: pick a cluster instead of an error

Status: design (small change), chosen by the user on 2026-12-15 (option A: "ok A then"), after
`k9s-rs` exited with "the kubeconfig has no contexts" on a kubeconfig of 11 clusters and 11
users of the same names. k9s 0.51 and sofka 0.28.6 both open on an empty screen (`n/a`, no
explanation); k9s-rs should do better than either.

## Goals

1. When the kubeconfig has **no contexts at all**, k9s-rs doesn't exit: it opens the context
   picker (as `k9s-rs ctx` does), with a reason line `the kubeconfig has no contexts: these are
   its clusters, each with the user of the same name (nothing is written to the kubeconfig)`.
2. The picker lists one entry per cluster that has a **user of exactly the same name**, named
   after the cluster (as `aws eks update-kubeconfig` names its contexts), cluster = user = that
   name, namespace `default` (or `default_namespace` from the k9s-rs config, as for any
   context). Each is marked as built from a cluster and user (e.g. a dim `cluster + user` in the
   row) so it's clear the kubeconfig still has no context.
3. `enter` connects to it like any context: the pair exists **only in memory** (added to the
   in-memory kubeconfig k9s-rs reads), so credentials (exec plugins such as `aws eks get-token`),
   `--readonly`, per-context config matching (on the cluster name), `:ctx` switching and
   `--context <cluster name>` all work unchanged. **The kubeconfig file is never written.**
4. No pairs at all (clusters and users never share a name, or none exist): the picker opens
   empty with the reason `the kubeconfig has no contexts, and no cluster has a user of the same
   name` and the existing how-to (the `kubectl config set-context` line) shown under it; `q`
   quits. No error exit, unless the kubeconfig can't be read at all.
5. A kubeconfig that has contexts behaves exactly as today (no extra entries are added).

## Non-goals

- No writing or offering to write contexts; no guessing pairs with different names; no change
  when some contexts exist but are broken (that keeps today's message).

## Anti-goals

- Never pair a cluster with a differently named user; never touch `~/.kube/config`.

## Approaches

- **Chosen (A):** open the picker with in-memory cluster+user pairs.
- Rejected (B): the normal screen with a header note (still nothing to connect to); keeping the
  error (the user doesn't like it).

## Left to the builder

Where the pairs are added (one place both listing and connecting use, so they agree), the row
marker's look, picker behaviour with zero rows, tests (listing, connect options, `--context`
naming a pair, no pairs → empty picker, contexts present → unchanged, the file untouched),
README (kubeconfig section) and a snapshot of the picker with pairs.
