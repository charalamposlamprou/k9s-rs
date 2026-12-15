# Reconnect when the kubeconfig moves the cluster

Status: design (small change), asked for by the user on 2026-12-15 ("yes add it"), after a kind
cluster was re-created on a new port and a running k9s-rs kept retrying the old address
(`connection refused` every 5 s) until restarted.

## Goals

1. While the connection to the API server keeps failing with a connect-level error (refused,
   unreachable, DNS, TLS handshake), k9s-rs re-reads the kubeconfig (same `--kubeconfig` /
   `KUBECONFIG` it started with, the same in-memory pairing of v0.48) **at most every 5 s**,
   only after the second consecutive failure.
2. If the current context's connection details changed (server URL, CA data/file, client
   cert/key, token, exec command/args/env, or the cluster/user it points to), k9s-rs reconnects
   to the same context with the new details, keeping the view stack, namespace scope, filters
   and marks as a reconnect does; flash `✓ kubeconfig changed: reconnected to <context>
   (<server>)`.
3. If the context is no longer in the kubeconfig, flash once `<context> is no longer in the
   kubeconfig: :ctx to pick another` and keep retrying the old details (no picker forced).
4. Nothing changes while the connection works, or when the kubeconfig is unchanged (no
   reconnect loop); auth errors (401/403) and credential-plugin failures don't trigger it (they
   have their own handling, `L`).
5. The kubeconfig is only read, never written. Read-only state, guardrails and per-context
   config are applied as for the same context today.

## Non-goals

- No file watcher; no following a renamed context; no switching contexts on its own.

## Approaches

- **Chosen:** re-read on repeated connect failures (cheap, only when broken).
- Rejected: watch the kubeconfig file (fires on unrelated edits, platform quirks); re-read on
  every retry (needless I/O when the file hasn't changed).

## Left to the builder

How "connection details" are compared (e.g. the resolved `ClusterInfo` + a digest of the
resolved cluster/user entries), where the check hooks into the existing retry, tests
(FakeCluster/connector: changed server → one reconnect with the same views; unchanged → none;
context removed → one flash; auth error → no re-read; the file untouched), README (Credential
plugins / connection section).
