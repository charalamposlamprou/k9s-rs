# M23: Richer views Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Grouped explain with a headline and recent evidence, a command list under the `:` prompt, describe in colour, and pretty JSON log lines.

**Architecture:** Each change stays in the module that owns the behaviour:
- explain: model in `src/model/explain.rs`, gathering in `src/explain_gather.rs`, state in `src/app/explain.rs`, drawing in `src/ui/explain.rs`;
- the prompt: model in `src/app/prompt.rs`, drawing in `src/ui/mod.rs` (`draw_prompt`);
- describe: `src/ui/text.rs`;
- JSON logs: `src/ui/logs.rs`, `src/app/keymap.rs` and the logs view state.

**Tech Stack:** Rust 2024, ratatui 0.30, serde_json, insta.

**Spec:** `docs/superpowers/specs/2026-12-07-parity-design.md`, section "M23".

## Global Constraints

- `App::update` stays pure. Tests use `FakeCluster`.
- Colour never carries meaning alone: every coloured state also has its word.
- Search highlighting (describe, YAML) always draws on top of the new colours.
- Drawing stays cheap. Nothing parses or allocates per frame beyond the visible lines: JSON is parsed per visible line or cached per line, and describe styling looks only at the line being drawn.
- Every behaviour change is unit-tested. Changed snapshots are reviewed as intended.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean before each commit.

## Review Focus

- **Explain on a healthy object:** a headline such as `Deployment/web is Ready (3/3)` and the single `No problems found` finding. No empty group headings, and no `0 findings` oddity: say `no findings` or `1 finding`.
- **The command list on a 24-row terminal while typing a single letter:** at most 10 entries, nothing drawn outside the screen, and `esc` closes the prompt and the list together.
- **Describe of a Secret:** the data values are still not shown decoded. Colouring changes no text.
- **A JSON log line with nested objects or arrays and a 2 kB message:** it renders on one line (or wrapped with `w`) without panicking. Non-object JSON (`"str"`, `[1,2]`, `42`) is left raw.
- **The filter and `!` warn+ with JSON mode on:** both match the raw line, as specified, and the level colour agrees with what `!` counts as a warning or error.

---

### Task 1: Explain, grouped

**Files:**
- Modify `src/model/explain.rs`:
  - add `pub enum Group { Containers, Scheduling, Rollout, Volumes, Evidence, Other }` and `Finding::group`;
  - add `pub fn headline(input: &ExplainInput) -> String`.
- Modify `src/app/explain.rs`: the cursor moves over findings only, never headings.
- Modify `src/ui/explain.rs`: the headline row, group headings and the title count.
- Tests go in `src/model/explain/tests.rs`, `src/app/tests.rs` and `src/ui/tests.rs`.

- [ ] **Tests:**
  - Every existing rule sets a sensible group:
    - container states, probes and OOM → Containers;
    - Pending, FailedScheduling and node pressure → Scheduling;
    - replicas, rollout, a stalled Deployment, Job failures and CronJob → Rollout;
    - PVC → Volumes;
    - anything else → Other.
  - **Headline:**
    - a pod in ImagePullBackOff → `Pod/<name> is ImagePullBackOff (0/1 ready)`;
    - a Deployment → `Deployment/<name> is <STATUS from M22> (<ready>/<desired>)`;
    - otherwise `<Kind>/<name>`.
  - **Recent evidence:**
    - The object's Warning events from the last hour, newest first, appear as `Group::Evidence` entries with the severity Info and the title `HH:MM:SS  <reason>: <message>`.
    - This includes events a specific finding already explained. The consumed-event logic still stops them from appearing as separate *findings*.
  - **Title:** the findings count excludes Evidence entries.
  - **Drawing:** the snapshot of the badimage pod shows:
    - the headline;
    - a `Containers` heading with its finding;
    - a `Recent evidence` heading with 3 timed lines.
  - **Cursor:**
    - `j` and `k` skip headings;
    - `enter` on an evidence entry opens that object's events (`Evidence::Events`);
    - `enter` on a finding behaves as today.
- [ ] **Implement.** Within a group, findings stay worst first. Groups are drawn in the order of the `enum`, with Evidence last, and only when they have entries.
- [ ] **Commit:** `M23: explain groups findings under a headline, with recent evidence`.

### Task 2: Command prompt with a list

**Files:**
- Modify `src/app/prompt.rs`: matching and ranking, entries with a label and a kind tag, and recent commands from the existing history.
- Modify `src/ui/mod.rs` (`draw_prompt`): a list box under the prompt line, at most 10 rows.
- Remove the ghost text.
- Tests go in `src/app/prompt.rs` tests and `src/ui/tests.rs`.

- [ ] **Tests:**
  - Typing `de` lists `deployments` (with its short name `deploy` shown dim beside it) and `describe`-like commands, ranked as follows:
    1. prefix matches, shortest first;
    2. word-start matches (`rs` → `replicasets` via the short name);
    3. subsequence matches.
  - At most 10 entries.
  - `↓`/`↑` move the highlighted entry; `tab` completes the highlighted entry into the input; `enter` runs the highlighted entry if one is highlighted, or the typed text otherwise.
  - Recent commands come first while the input is empty, up to 5, tagged `recent`.
  - Aliases from config are listed and tagged `alias`.
  - `esc` closes the prompt and the list.
  - Snapshots at 120×40 and 80×24.
  - At 80×24 the list never draws beyond the screen and never covers the prompt line.
- [ ] **Implement.** Kind tags are drawn dim on the right of each row: `kind`, `alias`, `cmd` or `recent`.
- [ ] **Commit:** `M23: the command prompt lists matches as you type`.

### Task 3: Describe in colour

**Files:** Modify `src/ui/text.rs`. It needs to know a document is a describe (check how `TextView` marks YAML; add the same for describe). Tests go in `src/ui/tests.rs`.

- [ ] **Tests**, on a describe of crashy and on a cell-level style check:
  - Field names (`Name:`, `Status:`, a container's `State:`) are in the header/key style.
  - `CrashLoopBackOff`, `Error`, `OOMKilled`, `ImagePullBackOff`, `ErrImagePull`, `False` (as a condition or ready value) and a non-zero `exit code N` are in the error style.
  - `Running`, `True` and `Ready` are in the ok style.
  - A `Warning` row in Events is in the warn style.
  - A search match inside a coloured value still shows the match style.
  - The text of every line is unchanged.
- [ ] **Implement.** Style by token on the line, at draw time. No change to `src/render/describe.rs` output.
- [ ] **Commit:** `M23: describe in colour`.

### Task 4: JSON log lines

**Files:**
- Modify `src/app/keymap.rs`: in logs, `J` toggles JSON. Check that it is free in the logs keymap.
- Modify the logs view state, wherever `wrap`/`timestamps` live.
- Modify `src/ui/logs.rs`, the key grid's logs group and the `?` help.
- Tests go beside each file.

- [ ] **Tests:**
  - With JSON on:
    - `{"level":"error","msg":"boom","user":"a","n":3}` draws `ERROR boom user=a n=3`, with `ERROR` in the error style.
    - The level keys `level`, `lvl` and `severity` are recognised.
    - The message keys `msg` and `message` are recognised.
    - `ts` and `time` are dropped when timestamps are off, and shown first when on.
    - Nested values print as compact JSON.
  - Non-object and invalid JSON lines are unchanged.
  - The filter matches the raw text.
  - The title shows `json` among the mode words when on.
  - The grid shows `J json`.
- [ ] **Implement.** Cache the pretty form per line index: invalidate when lines are trimmed, and parse only lines that start with `{`.
- [ ] **Commit:** `M23: J pretty-prints JSON log lines`.

### Task 5: Verify on kind, review, ship

- [ ] On kind, using the release build and the capture script, check:
  - the explain of badimage and of a healthy deployment;
  - `:de` showing the list at 160×45 and 80×24;
  - the describe of crashy in colour;
  - JSON logs. Add a pod that logs JSON to `scripts/dev-cluster.sh seed`, for example `shop/jsonlog`, a busybox loop printing JSON lines.
- [ ] Update `README.md`, and the M23 row in PLAN.md.
- [ ] Run the whole-branch review, then open the PR with `release:minor`. Merge only on green CI, gating on the `gh pr checks --watch` exit status. Check the release and the formula.
