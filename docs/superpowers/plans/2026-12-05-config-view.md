# `:config` View and In-App Editing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show which settings apply and where each one comes from, and let the user edit the config file from inside k9s-rs, with the changes applied without a restart.

**Architecture:**
- `Config` gains `explain(context, cli_readonly) -> Vec<Explained>`, which reports each effective setting and its source. It is pure and tested.
- `:config` opens a document view built from that list.
- `e` in that view emits `Effect::EditConfig`. The event loop runs it like resource editing (suspend, `$KUBE_EDITOR`/`$EDITOR`/`vi`), but on a temp copy. The copy only replaces the real file once it parses, so a typo can never leave a broken config behind.
- A valid result arrives as `AppEvent::ConfigReloaded { config, warnings }`, and the App re-applies the settings.

**Tech Stack:** Rust 2024, ratatui 0.30, toml, insta.

**Spec:** this conversation, approved 2026-12-05. `:config` shows the file and the effective settings with their sources. `e` edits it in `$EDITOR`, creating it from a commented template if missing. Changes apply on save without a restart. `--readonly` still wins. An error reopens the editor with the error on top.

## Global Constraints

- `App::update` stays pure. File reads and writes, and the editor, live in the event loop or executor.
- The real config file is written only with valid content, atomically (temp file in the same directory, then rename). If the user quits the editor without a valid file, the original is untouched.
- `--readonly` always wins. Turning `readonly` on or off in the file must change the cluster client too, not only the header.
- The config schema is unchanged. This feature only reads and writes the same file.
- Logs go to the file. Never print to stdout while the TUI is up.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must be clean before each commit.

## Review Focus

- **The user saves an invalid file, then quits without fixing it.** The real file is unchanged, and a flash says the edit was discarded and why.
- **The file doesn't exist yet.** `:config` says so. `e` creates the parent directory, opens the template, and writes the file only if the result is valid.
- **The file switches the current context's `readonly` from true to false while `--readonly` was not passed.** Write keys come back, and the cluster client accepts writes. With `--readonly` passed, nothing changes.
- **`--config PATH` was given.** The view shows and edits that file, not the default path.
- **The editor exits non-zero, or is missing.** A flash shows the error, and nothing is written.

---

### Task 1: Explained settings and the `:config` view

**Files:**
- `src/config.rs`: add `explain`, plus a `Source` enum.
- `src/app/mod.rs` and `src/app/command.rs`: the `config` keyword opens a document view.
- `src/app/views.rs` if needed.
- `src/ui/help.rs`: add the key.
- `README.md`.
- Tests beside each.

**Interfaces (Produces):**
- `pub enum Source { Flag, Context(usize, String) /* index and its match */, TopLevel, Guess, Default }`
- `pub struct Explained { pub key: &'static str, pub value: String, pub source: Source }`
- `impl Config { pub fn explain(&self, context: &str, cli_readonly: bool) -> Vec<Explained> }`. It covers `readonly`, `skin`, `default_namespace`, `default_view`, `alias`, `badge` (with `Guess` when it comes from the name), the number of `aliases` and the number of `guardrails`.
- App holds `config_path: Option<PathBuf>` and `config_exists: bool`, set by `main`.

**Steps:**
- [ ] **Tests:**
  - `explain` reports `Flag` for readonly when `cli_readonly` is set.
  - It reports `Context(i, "*payments*")` when a section sets the key, and `TopLevel` or `Default` otherwise.
  - The badge comes out as `Guess` for `payments-prod` with no config.
  - App: `:config` opens a view whose lines include the file path (or `not created yet`), the current context, and one line per setting such as `readonly  true   (from [[context]] #1 match "*payments*")`. The aliases and guardrails are listed below.
  - Snapshot of the view.
  - `:config` is in help and in completion.
- [ ] Implement the change, then commit: `:config shows the settings in effect and where each comes from`.

### Task 2: Edit, validate, apply

**Files:**
- `src/tui/suspend.rs`: add `edit_config`.
- `src/tui/mod.rs`: handle `Effect::EditConfig`, reconnect when readonly changes.
- `src/app/mod.rs`: `e` in the config view, `AppEvent::ConfigReloaded`, re-apply settings.
- `src/config.rs`: add `TEMPLATE` (commented) and an atomic `save(path, text)`.
- Tests.

**Interfaces:**
- `Effect::EditConfig { path: PathBuf }`
- `pub async fn edit_config(path: &Path) -> Result<Option<(Config, Vec<String>)>, String>`. It returns `None` when the content is unchanged, or when the user gave up after an error.
- `AppEvent::ConfigReloaded { config: Config, warnings: Vec<String> }`
- `App::reload_config(&mut self, config: Config, warnings) -> Vec<Effect>`. It recomputes `settings_for(current context, cli_readonly)` and updates:
  - aliases (registry);
  - guardrails;
  - badge/alias pills;
  - skin (via `Effect::SetSkin`).
  
  If the effective readonly changed, it emits `Effect::SwitchContext(current)`, so the cluster client is rebuilt with the same value. That uses the existing generation-safe path.

**Steps:**
- [ ] **Tests:**
  - `edit_config` with a fake editor command (a script that writes given content): valid content is saved atomically and returned.
  - Invalid content reopens with `# error: <message>` lines at the top. If the user then makes no change, it returns `None` and the original file is byte-identical.
  - A missing file starts from `TEMPLATE`. The parent dir is created only when saving.
  - App: `ConfigReloaded` updates the badge, alias, guardrails and aliases at once, and flashes `✓ config reloaded` (or the first warning).
  - A readonly change emits `SwitchContext(current)`. With `cli_readonly`, there is no switch and readonly stays on.
  - `e` outside the config view keeps its old meaning.
- [ ] Implement the change, then update the README ("Config file": `:config`, `e`, applied on save). Commit: `Edit the config from :config; changes apply without a restart`.

### Task 3: Verify on kind, review, ship

- [ ] Drive the release build on kind with a fake `EDITOR` script:
  - `:config` with no file, then `e`, which creates it with a badge;
  - the header shows the badge right away;
  - an invalid edit leaves the file untouched;
  - setting `readonly = true` shows READONLY and refuses `ctrl-d`;
  - setting it back allows `ctrl-d` again.
- [ ] Review, PR, merge with `release:minor` (v0.11.0), check the release and the formula, mark it done in PLAN.md, and delete the kind cluster.
