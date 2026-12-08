# Argument completion in the `:` prompt Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `:pods ap` completes to a namespace, and `:ctx pr` to a context. The top match shows greyed after the input, as k9s does, and `tab` accepts it. The M23 list also shows argument matches. Kinds get the greyed completion back as well.

**Why:** found in manual testing (2026-12-08). Typing `:pods ap` gives nothing, while k9s shows `pod all` greyed and `tab` completes it.

**Architecture:**
- **Prompt model:** `src/app/prompt.rs` suggests for the token under the cursor. The first word is a command or kind, as today. The second word is a namespace, after a kind that is namespaced or unknown, or a context, after `ctx`/`context`/`contexts`.
- **Namespace source:** the app keeps a cached namespace list (`App::namespaces: Vec<String>`, plus when it was fetched). It is filled by `Effect::ListNamespaces`, fetched through `Cluster::list` on the namespaces kind:
  - when a context connects;
  - when the `:` prompt opens, if the list is older than 30 s.

  It is never fetched per keystroke.
- **Greyed text:** the ghost (`Prompt::ghost`) comes back. It is the remainder of the highlighted entry, or of the top entry when that entry starts with the typed token (case-insensitive prefix). `tab` completes into the input.

**Tech Stack:** Rust 2024, ratatui 0.30, insta.

## Global Constraints

- `App::update` stays pure, and the namespace list arrives as an `AppEvent`. No API call per keystroke.
- **Fallbacks when namespaces can't be listed** (forbidden or error): suggest the favourites (the `0`–`9` namespaces), the current namespace, and `all`. No flash, logged once.
- **Ranking:** use the same three classes as kinds (prefix, then word start, then subsequence). `all` and recent namespaces (favourites, most recent first) rank first within their class.
- **Enter:** runs the typed text unless a row is highlighted (unchanged). The greyed text is accepted only with `tab` (or `→`, as today).
- No suggestions after flag words: a token starting with `-`, and the token after `-l`/`-f`.
- Every behaviour change is unit-tested. Review changed snapshots as intended. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean before committing.

## Review Focus

- **`:pods ` (a trailing space, nothing typed):** the list shows `all`, then favourites, then the rest, up to 10. The greyed text is the top entry.
- **`:pods kube-sys` on a cluster where listing namespaces is forbidden:** the favourites still complete, with no error flash.
- **`:pods -l app=we`:** no namespace suggestions while typing a selector.
- **`:ctx ` with 40 contexts:** they are ranked and capped at 10, and `tab` completes the greyed one.
- **A context switch:** the namespace cache is cleared and refetched for the new context, so namespaces never mix across clusters.

---

### Task 1: Namespace cache and argument completion

**Files:**
- Modify `src/app/prompt.rs`: token-aware suggestions, the ghost, and `tab` completing the current token only.
- Modify `src/app/mod.rs`: the `namespaces` cache, `Effect::ListNamespaces`, `AppEvent::Namespaces`, the refresh rules, and clearing on a context switch.
- Modify `src/tui/mod.rs`: the executor runs the list with a 5 s timeout.
- Modify `src/ui/mod.rs` (`draw_prompt`): draw the ghost dim after the input.
- Tests go in `src/app/prompt.rs`, `src/app/tests.rs` and `src/ui/tests.rs`.

- [ ] **Tests:**
  - **Prompt:**
    - `pods ap`, with namespaces `apps`, `api-gateway` and `kube-system`, lists `apps` and `api-gateway`, and the ghost is `ps`.
    - `tab` gives `pods apps`.
    - `pods ` lists `all` first, then favourites.
    - `ctx pr` lists contexts.
    - `pods -l app=we` lists nothing.
    - `dep` has the ghost `loyments`.
    - Enter with nothing highlighted runs as typed.
  - **App:**
    - Opening `:` with a stale or empty cache emits `ListNamespaces`; a fresh cache emits nothing.
    - A context switch clears the cache.
    - A forbidden list falls back to favourites without a flash.
  - **UI:** a snapshot of `:pods ap` at 120×40, showing the ghost and the list.
- [ ] **Implement** to the constraints above.
- [ ] **Commit:** `Prompt: complete namespaces and contexts, with the greyed top match`.

### Task 2: Verify on kind, review, ship

- [ ] On kind (seeded), using the release build, check:
  - `:pods sh` shows `op` greyed; `tab` then `enter` opens `pods(shop)`;
  - `:ctx ` lists contexts.
- [ ] Update the README (command prompt section).
- [ ] Review, then open the PR with `release:minor`. Merge only on green CI, then check the release and the formula.
