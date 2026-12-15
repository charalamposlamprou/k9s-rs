# Contexts: pairs always listed, AWS SSO login on `L`, delete what you pick

Status: design (small project, three related changes), asked for by the user on 2026-12-15:
"when i make cluster-up … i could only see the local cluster and not the rest" (pairs), "do the
aws sso login, and only what i pick" (login, delete), "ok go".

## 1. Cluster + user pairs, always

v0.48 adds an in-memory context per cluster with a user of the same name only when the
kubeconfig has no contexts. After `make cluster-up` added `kind-local-k8s-cluster`, the 11 EKS
pairs disappeared.

- Add a pair for every cluster that has a user of exactly the same name, **unless** a real
  context already uses that cluster, or already has that name. Real contexts are listed first
  (as today, then sorted as the picker sorts); pairs keep the dim `cluster + user` marker.
- Startup is unchanged when there is a usable current context (it connects). With no contexts
  at all, v0.48's picker behaviour stays.
- `--context <cluster name>`, `:ctx`, per-context config matching (on the name) work for pairs
  as in v0.48. Still in memory only; the kubeconfig is never written by this part.

## 2. AWS SSO login on `L`

`L` today re-runs the failed credential plugin with the terminal. For `aws eks get-token` with
an expired SSO session that can't help: it fails again with "run aws sso login".

- A plugin failure is an **AWS SSO login needed** when its command is `aws` (basename) and its
  message says the SSO session/token expired or is invalid (match the AWS CLI's texts: "SSO
  session associated with this profile has expired or is otherwise invalid", "Error loading
  SSO Token", "Token has expired and refresh failed", "aws sso login"). Then:
  - the error line reads `AWS SSO session expired — L runs aws sso login[ --profile P]`;
  - `L` runs `aws sso login` with `--profile P` from the `--profile` value in the exec
    config's args (else `AWS_PROFILE` in its `env`, else none; `--profile` wins, as in the AWS
    CLI), with the exec config's `env` entries, taking the terminal like the shell (the browser opens as the CLI does);
  - when it exits 0, k9s-rs retries the connection at once **to the same context, keeping the
    views** when it was a reconnect or a failed kubeconfig follow (v0.49), or connecting as the
    `:ctx` it came from; when it fails, flash `aws sso login failed (exit N)`.
- Other plugins (kubelogin, gke, …) keep today's `L`.
- Also from v0.49's review: after a failed kubeconfig follow, the flash says
  `reconnecting to <ctx>: …` (not `switching to`), and a login there keeps the views; a later
  kubeconfig change is still followed after the login is dismissed or done.
- **At startup** (before the TUI), an expired SSO session is handled like other credential
  plugins that need the terminal: k9s-rs prints `running aws sso login[ --profile P]…`, runs
  it, and connects quietly once more; it exits naming `aws sso login[ --profile P]` as the fix
  only if the login fails or the session is still expired.
- `k9s-rs explain`: the same as startup when stdin and stdout are a terminal; piped, it doesn't
  log in and the error names `aws sso login[ --profile P]` as the fix.

## 3. Delete a context you pick (`ctrl-d` in `:ctx`)

The first k9s-rs feature that writes the kubeconfig; only on an explicit pick and confirm.

- `ctrl-d` on a row of the `:ctx` picker opens a confirm (Cancel default) listing exactly what
  is removed from the kubeconfig:
  - a real context: the context; plus its cluster and its user **only if no other context
    uses them** (and no other pair would be left without them — i.e. never remove a
    cluster/user another context references);
  - a `cluster + user` pair: that cluster and that user;
  - when it is the current context (or the one k9s-rs is connected to): say so (`this is the
    current context; k9s-rs stays connected until you switch`).
- On confirm: first a backup of every kubeconfig file in use (the `--kubeconfig` path, or each
  file of `KUBECONFIG`, or `~/.kube/config`) next to it as
  `<name>.k9s-rs-<YYYYMMDD-HHMMSS>.bak` (mode 0600, never overwriting; a failed backup removes
  the ones it made and changes nothing); then `kubectl config delete-context`,
  `delete-cluster`, `delete-user` as needed, as `kubectl config delete-X [--kubeconfig P] --
  NAME` (the `--` so a name starting with `-` isn't read as an option), with the same
  `KUBECONFIG`/`--kubeconfig` so kubectl edits the file that holds each entry; 10 s timeout per
  call. Flash `✓ deleted <what> (backup: <path>)`, or the kubectl error (nothing more is
  attempted after a failure): a warning when nothing was changed yet, an error ending
  `(done: <what>; backup: <paths>)` when part of the delete already happened.
  `kubectl` missing → `! kubectl not found: nothing changed`.
- **Several kubeconfig files:** each file is read on its own; if an entry to remove is in more
  than one file, the delete is refused before the confirm and again just before any change —
  `<name> is also in <file>: kubectl removes only the first; nothing changed` (kubectl would
  delete the first copy only, and the second would silently take its place).
- Refused in `--readonly` (`read-only mode: changes are disabled`). A read-only context in
  config doesn't block it (the kubeconfig isn't the cluster). Guardrails: a rule with action
  `delete` and `resources = ["contexts"]` blocks it, and so does a `delete` rule with no
  `resources`; a rule's `contexts` globs match the context being deleted. The confirm opens
  only while the picker is on top with no other overlay.
- After a delete the picker re-reads the kubeconfig and shows what remains (pairs included).
- Help: `ctrl-d  delete from the kubeconfig (asks; backs it up first)` in the `:ctx` section;
  the key grid shows it in the picker only, not in read-only.

## Non-goals

- No rename, no automatic cleanup, no "unused" detection, no stale markers (user: "only what I
  pick").

## Anti-goals

- Never write the kubeconfig without the confirm; never without the backup first; never remove
  a cluster or user another context still uses; never in `--readonly`.
- Tests never touch `~/.kube/config` (temp files only).

## Left to the builder

The SSO message matching table, how the login takeover reuses the shell/editor takeover, how
the delete runs kubectl (blocking task, timeout 10 s), README sections (Contexts, Credential
plugins, Config guardrails), tests per bullet.
