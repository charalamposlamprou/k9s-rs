# M12: Config and Safety Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A config file for defaults and aliases, remembered namespaces, per-context read-only, enforced guardrails, and dark/light/high-contrast skins.

**Architecture:** `src/config.rs` parses our own TOML schema into a `Config` (pure, tested); `src/state.rs` persists remembered namespaces per context; the app receives the effective settings for the current context (`Settings`) on start and on every `:ctx` switch. Guardrails are a pure evaluator consulted by `App` before any confirmation. The palette becomes a runtime value (`theme::set(Palette)`), chosen from config or detected from the terminal background before the TUI starts.

**Tech Stack:** Rust 2024, `toml` + serde, ratatui 0.30, crossterm (OSC 11 query).

**Spec:** `docs/PLAN.md`, section "M12: Config and safety".

## Global Constraints

- `App::update` stays pure (config and state are read/written by `main`/the executor, never by `App`).
- Every behaviour change unit-tested; UI changes get insta snapshots.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean before each commit.
- Config path: `$XDG_CONFIG_HOME/k9s-rs/config.toml` (default `~/.config/k9s-rs/config.toml`), overridable with `--config PATH`; a missing file is an empty config; a broken file is a startup error naming the line.
- Schema (our own):
  ```toml
  default_namespace = "shop"        # optional
  default_view = "deployments"      # optional
  readonly = false                  # optional
  skin = "auto"                     # auto | dark | light | high-contrast
  [aliases]                         # alias = resource name or "name args"
  dp = "deployments"
  web = "pods shop app=web"
  [[context]]                       # first matching section wins per key
  match = "*prod*"                  # glob on the context name
  readonly = true
  skin = "light"
  default_namespace = "payments"
  [[guardrail]]
  contexts = ["*prod*"]             # globs; omitted = any
  namespaces = ["*"]
  resources = ["*"]                 # plural names, e.g. "deployments"
  actions = ["delete", "kill"]      # delete kill edit shell scale restart cordon drain trigger rollback
  deny = true                       # or: confirm = "type-name"
  reason = "never delete in prod"
  ```
- Read-only precedence: `--readonly` always wins; else a matching `[[context]]` `readonly`; else the top-level `readonly`. Re-evaluated on every `:ctx` switch; `KubeCluster` gets the same value.
- Guardrails: every matching rule applies; any `deny` blocks (flash `blocked by guardrail: <reason>`); `confirm = "type-name"` turns the dialog into one that needs the object's name typed before `Enter` works; rules never weaken the default confirmation. Bulk actions check every target.
- Remembered namespaces persist per context in `$XDG_STATE_HOME/k9s-rs/state.toml`, written atomically (temp file + rename) off the UI thread.
- Skins: `dark` (today's palette), `light`, `high-contrast`, our own colours; `auto` asks the terminal (OSC 11) with a 100 ms timeout before entering the TUI and falls back to `dark`; `:skin <name>` switches live.

## Review Focus

- A config with an unknown key: a warning in the log, not an error (forward compatibility); an unknown `action` in a guardrail: a startup error (a typo must not silently disable a rule).
- Two guardrails, one `confirm` and one `deny`, both matching: deny wins.
- `:ctx` from a read-only context to a writable one: the header's `READONLY` and the write keys come back; `--readonly` keeps them off.
- The state file is unwritable: a log warning, the app keeps working.
- OSC 11 unanswered (tmux, some terminals): `dark`, no garbage on screen, no delay beyond 100 ms.

---

### Task 1: Config parsing and settings

**Files:** Create `src/config.rs`. Modify `Cargo.toml` (`toml`), `src/cli.rs` (`--config`), `src/main.rs`. Tests in `config.rs`.

**Interfaces:** `pub struct Config {…}` mirroring the schema; `pub fn load(path: Option<&Path>) -> Result<Config, String>`; `pub fn parse(text: &str) -> Result<Config, String>`; `pub struct Settings { pub readonly: bool, pub default_namespace: Option<String>, pub default_view: Option<String>, pub skin: Skin, pub aliases: Vec<(String, String)>, pub guardrails: Vec<Guardrail> }`; `impl Config { pub fn settings_for(&self, context: &str, cli_readonly: bool) -> Settings }`; `pub fn glob(pattern: &str, text: &str) -> bool` (`*` and `?`).

- [ ] Tests: full example parses; empty and missing file; broken TOML error names the line; unknown key warns; unknown guardrail action errors; `settings_for` precedence (cli > context > top) and first-match-wins per key; glob cases.
- [ ] Implement; commit `M12: config file`.

### Task 2: Aliases, defaults, per-context read-only, remembered namespaces

**Files:** Create `src/state.rs`. Modify `src/model/registry.rs` (user aliases), `src/app/mod.rs` (`App::apply_settings`), `src/tui/mod.rs` (connector applies settings; state writes), `src/main.rs`. Tests.

**Interfaces:** `Registry::with_aliases(self, aliases: &[(String, String)]) -> Registry` (an alias with arguments expands to the full command line); `App::apply_settings(&mut self, settings: Settings)`; `AppEvent::ContextSwitched` gains `settings: Settings`; `pub fn load_state(path) -> State`, `pub fn save_state(path, &State)` (atomic); `Effect::SaveNamespaces { context, namespaces }`.

- [ ] Tests: `:dp` and `:web` (expands to `pods shop app=web`); default view/namespace used at start; switching into a read-only context sets `readonly` (header and hints) and back; `--readonly` wins; remembered namespaces load per context and an `Effect::SaveNamespaces` follows a new one; atomic save round-trips; unwritable path logs and returns.
- [ ] Implement; commit `M12: aliases, defaults, per-context read-only, remembered namespaces`.

### Task 3: Guardrails

**Files:** Create `src/model/guardrail.rs`. Modify `src/app/mod.rs` (consult before every write action), `src/app/overlay.rs` (typed confirmation), `src/ui/overlay.rs`. Tests.

**Interfaces:** `pub enum Verdict { Allow, Deny(String), TypeName }`; `pub fn evaluate(rules: &[Guardrail], context: &str, namespace: Option<&str>, resource: &str, action: Action) -> Verdict`; `Confirm.typed: Option<String>` (the name that must be typed) and `Confirm.input: String`.

- [ ] Tests: deny matches by each glob field; deny beats confirm; non-matching rules ignored; `ctrl-d` in a matching context flashes `blocked by guardrail: never delete in prod`; a `type-name` rule makes `Enter` do nothing until the name is typed; bulk delete checks every target; snapshot of the typed dialog.
- [ ] Implement; commit `M12: guardrails`.

### Task 4: Skins

**Files:** Modify `src/ui/theme.rs` (runtime palette), create `src/tui/background.rs` (OSC 11 query + parse), modify `src/app/command.rs` (`skin`), `src/app/mod.rs` (`Effect::SetSkin`), `src/main.rs`. Tests.

**Interfaces:** `pub struct Palette {…}` with `dark()`, `light()`, `high_contrast()`; `theme::set(Palette)`, `theme::current() -> Palette`; `pub fn parse_osc11(reply: &[u8]) -> Option<bool /* is dark */>`; `pub fn detect(timeout: Duration) -> Option<bool>`.

- [ ] Tests: `parse_osc11` for `rgb:ffff/ffff/ffff` (light), `rgb:0000/0000/0000` (dark), 2- and 4-digit forms, garbage → None; `:skin light` emits `SetSkin`; snapshots rendered with the light palette (colours checked on a cell).
- [ ] Implement; commit `M12: skins`.

### Task 5: Verify on kind, document, ship

- [ ] On kind with two contexts (`k9srs-dev`, `k9srs-b`): a config with a `*-b` read-only context and a guardrail denying delete in `*dev*`: `ctrl-d` in dev flashes the reason; `:ctx kind-k9srs-b` shows READONLY and no write keys; `:ctx` back restores; an alias opens its view; `skin = "light"` renders; remembered namespaces survive a restart.
- [ ] README (config reference), PLAN.md M12 notes; verification; whole-branch review; PR; merge; check release and formula; mark done; final report.
