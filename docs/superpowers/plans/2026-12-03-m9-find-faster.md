# M9: Find Things Faster Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Get to the right object in fewer keystrokes: label and fuzzy filters, command arguments, command history, jump to owner, copy a name.

**Architecture:** The `/` prompt grows a small grammar (`-l` re-watches server-side on enter, `-f` filters rows fuzzily as you type); `:` commands take order-free arguments; history lives in `App` as canonical command strings; jump-to-owner uses an owner reference projected into each `Row`; copy is a new `Effect::Copy` the executor carries out (native clipboard command, OSC 52 fallback).

**Tech Stack:** Rust 2024, ratatui 0.30, kube 5, tokio.

**Spec:** `docs/PLAN.md`, section "M9: Find things faster".

## Global Constraints

- `App::update` stays pure; Kubernetes only through `trait Cluster`; `FakeCluster` for tests.
- Every behaviour change unit-tested; UI changes get insta snapshots.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean before each commit.
- Keys (tables): `/-l <selector>` (applied on enter), `/-f <text>` (live), `[` back, `]` forward, `-` previous command, `J` (shift-j) jump to owner, `c` copy name.
- `esc` order in a table: clear the row filter, then the label filter (re-watch without it), then faults-only, then back.
- The title shows `<-l app=web>` while a label filter is active and `</-f web>` for a fuzzy filter.
- Command arguments are order-free: `/x` → row filter, a token with `=`, `!=`, ` in (` or ` notin (` → label selector, `all`/`-A`/`*` → all namespaces, anything else → namespace; at most one of each, else an error flash.
- History keeps at most 50 entries, de-duplicates consecutive repeats, and only resource commands (`:po shop`, not `:q`/`:ctx`).

## Review Focus

- `/-l` with an invalid selector: the watch error shows in the table (existing reconnecting path) and `esc` drops it.
- `/-l` on a drilled-down view (pods of a deployment): the selectors are ANDed (`app=web,tier=db`), and clearing it restores the drill selector.
- `-` with no previous command: nothing happens (no flash spam).
- `J` on an object without a controller owner, or whose owner kind isn't served: a flash, no view change.
- `c` with no clipboard command and no terminal OSC 52 support: the name is still reported in the flash so it can be copied by hand.

---

### Task 1: Label and fuzzy filters

**Files:** Modify `src/model/filter.rs`, `src/model/table.rs`, `src/app/mod.rs` (filter prompt + esc), `src/app/views.rs` (`TableView.label_filter`), `src/ui/table.rs` (title), `src/ui/mod.rs` (hints/help). Tests beside each.

**Interfaces:** Produces `Filter::new(raw)` accepting `-f text` (fuzzy: case-insensitive subsequence over the row name; `!` not supported for fuzzy); `TableView.label_filter: Option<String>`; `fn combined_selector(drill: Option<&str>, label: Option<&str>) -> Option<String>`.

- [ ] Tests: `fuzzy_matches_subsequences` (`-f wb1` matches `web-1`, not `db-0`); `label_filter_rewatches_with_the_selector_on_enter` (typing `/-l app=web` does not filter rows live; enter → `Unwatch(old)` + `Watch` with `label_selector: Some("app=web")`, same kind/namespace/parent); `label_filter_is_anded_with_a_drill_selector`; `esc_drops_the_label_filter_after_the_row_filter`; UI snapshot with `<-l app=web>` in the title.
- [ ] Implement; commit `M9: label and fuzzy filters`.

### Task 2: Command arguments

**Files:** Modify `src/app/command.rs`, `src/app/mod.rs` (`open` applies filter and labels). Tests in both.

**Interfaces:** `Command::Resource { name: String, namespace: Option<NsArg>, filter: Option<String>, labels: Option<String> }`.

- [ ] Tests: parse `po shop /web app=web,tier!=db` and every permutation of order; `po -A /x`; `po env in (a,b)` (spaces inside parentheses stay one token); two namespaces → `Err`; app test `command_with_filter_and_labels_opens_a_filtered_relabelled_view`.
- [ ] Implement; commit `M9: command arguments`.

### Task 3: Command history

**Files:** Modify `src/app/mod.rs`, `src/app/keymap.rs`, `src/ui/mod.rs` (help). Tests.

**Interfaces:** `App.history: Vec<String>`, `App.history_pos: usize`; `Action::HistoryBack`, `HistoryForward`, `HistoryToggle`.

- [ ] Tests: three commands then `[` `[` reopens the first, `]` the second; a new command after going back truncates the forward part; `-` swaps the last two; consecutive duplicates stored once; cap 50; `:q`/`:ctx` not recorded; `-` with one entry does nothing.
- [ ] Implement; commit `M9: command history`.

### Task 4: Jump to owner and copy name

**Files:** Modify `src/model/row.rs` (`owner`), `src/model/columns.rs` (project it), `src/model/registry.rs` (`lookup_kind(group, kind)`), `src/app/mod.rs`, `src/app/keymap.rs`, `src/tui/mod.rs` (`Effect::Copy`), new `src/tui/clipboard.rs`, `src/ui/mod.rs`. Tests.

**Interfaces:** `pub struct OwnerRef { pub api_version: String, pub kind: String, pub name: String }`, `Row.owner: Option<OwnerRef>` (the `controller: true` reference, else none); `Registry::lookup_kind(&self, group: &str, kind: &str) -> Option<&ResourceKind>`; `Effect::Copy(String)`; `pub fn copy(text: &str) -> Result<&'static str, String>` returning the method used (`pbcopy`, `wl-copy`, `xclip`, `xsel`, `osc52`).

- [ ] Tests: projection keeps only the controller owner; `J` on a ReplicaSet-owned pod pushes a `replicasets` table in the pod's namespace with the row filter `^<name>$`; no owner → flash; `c` returns `Effect::Copy(name)` and `AppEvent::Done(Ok("copied <name>"))` is flashed; clipboard command selection is a pure function of what's on PATH (`pick_clipboard(available: &[&str])`).
- [ ] Implement; commit `M9: jump to owner, copy name`.

### Task 5: Verify on kind, document, ship

- [ ] Drive with `tui_drive.py`: `/-l app=web` on pods (log line shows the selector), `/-f wb` live, `:po shop /web app=web`, `[`/`]`/`-`, `J` from a web pod to its ReplicaSet then `J` to the Deployment, `c` then `pbpaste` equals the name.
- [ ] README keys, PLAN.md M9 notes; verification; whole-branch review; PR with pasted output; merge; check release and formula; mark done.
