# SDD ledger — plan: docs/superpowers/plans/2026-12-04-m12-config-and-safety.md
Spec: docs/PLAN.md "M12: Config and safety". Branch m12-config-and-safety (from main 66e9605, v0.6.0).

## Pre-flight scan
| Pair / task | Shared | Finding |
|---|---|---|
| T1 / T3 | `Guardrail`, guardrail action enum | name clash with keymap `Action` → Ruling: `GuardAction` in src/config.rs |
| T1 / T2 / T4 | `Settings` (readonly, defaults, skin, aliases, guardrails) | T1 defines; T2 applies; T4 reads `skin` — ok |
| T2 / connector | per-context readonly must reach KubeCluster too | T2 computes Settings in the connector for the new context and builds KubeCluster with that readonly — ok |
| T2 "remembered namespaces" | spec says persisted per context | Ruling below |
| T3 / M10 bulk | bulk delete/kill check every target | T3 owns — ok |
| T4 / theme | palette is currently compile-time consts? | T4 owns the switch to a runtime palette — ok |
Ruling: guardrail action enum is `GuardAction` (delete kill edit shell scale restart cordon drain trigger rollback) in src/config.rs — avoids clashing with app::keymap::Action — cost: a rename.
Ruling: "remembered namespaces" = the namespace hint-bar list (most recent first) plus the last active namespace, per context. Start namespace precedence: -n/-A > matching [[context]] default_namespace > top-level default_namespace > remembered last namespace > kubeconfig namespace — explicit config beats memory — cost if wrong: one reorder.
Scan done.

## Progress
Task 1: dispatched (base 9b189a7)
Task 1: implementer done (9da148d); parse returns warnings; env var set in one test
Task 1: complete (commits 9b189a7..9da148d, review clean)
Task 1: minor (deferred → final wave): serde type errors lack section; relative path when no HOME/XDG; --config help omits ~/.config; unknown-key warnings only in log (T2 flashes them); env var mutation in test.
Ruling: config warnings are flashed once at startup (first warning, "+N more" in log) — the user otherwise never learns their key was ignored — cost: none.
Ruling: remembered namespaces flow: main/executor own State; ContextSwitched (and App start) carry the context's remembered {favorites, last}; App emits Effect::SaveNamespaces when they change; executor writes atomically off the UI thread — keeps App pure — cost: none.
Task 2: dispatched (base 9da148d)
Task 2: implementer done (a54ecc7); load returns warnings; dp builtin; picker reason replaced by warning flash
Task 2: complete (commits 9da148d..a54ecc7, review clean)
Task 2: minor (→ final wave): M1 overlapping :ctx can pair wrong cluster with settings (pre-existing race; fix: carry cluster/generation in ContextSwitched) — FIX IN FINAL WAVE (safety); M5 no test that connector passes settings.readonly to KubeCluster — FIX; -A with alias naming a ns; start ns not saved; two instances overwrite state; warning replaces picker reason.
Ruling: guardrail bulk + type-name → type the number of targets (e.g. "5") — one name can't stand for many — cost: different wording.
Ruling: a cluster-scoped object (node) matches a rule only if its namespaces is empty or contains "*" — a rule scoped to namespaces shouldn't catch nodes — cost if wrong: a node rule needs namespaces omitted.
Ruling: edit and shell (no confirmation today) get a typed dialog before proceeding when a type-name rule matches; deny flashes — rules never weaken, only add — cost: none.
Task 3: dispatched (base a54ecc7)
Task 3: implementer done (e812f4b)
Task 3: review 1 — Approved w/ Important: I1 namespace-scoped rule doesn't protect deleting the Namespace object; I2 delete rule doesn't cover kill.
Ruling: a Namespace object is evaluated with its own name as namespace — a rule protecting "payments" must protect deleting it — cost: none.
Ruling: `delete` in a rule also covers kill — kill is a stronger delete; rules should never be bypassed by the stronger key — cost if wrong: a user who wanted kill-but-not-delete must restructure.
Task 3: fix round 1/5 dispatched (I1, I2, M3 input cap + dialog height, M4 deny tests)
Task 3: fix round 1/5 (4 addressed, 0 open; commits e812f4b..d85b51c); re-review clean
Task 3: complete (commits a54ecc7..d85b51c, review clean)
Ruling: keep ratatui `unstable-rendered-line-info` for Paragraph::line_count — matches real wrapping; lock pins 0.30; an upgrade fails loudly — cost: a small rewrite on ratatui 0.31.
Task 3: minor (deferred): cursor at col 0 when input exactly fills width; char-count not display width; README line reflow (final wave); Cargo.toml comment for the feature (final wave).
Ruling: skin auto-detect is skipped (→ dark) when stdin/stdout isn't a TTY; inside tmux it sends the passthrough-free query and relies on the 100 ms timeout, draining any late reply before the TUI starts reading — Review Focus "no garbage" — cost if wrong: dark in tmux.
Task 4: dispatched (base d85b51c)
Task 4: implementer done (f4d1fd0); OSC11 + DA1 sentinel; not tried interactively
Task 4: complete (commits d85b51c..f4d1fd0, review clean)
Task 4: minor (→ final wave): EINTR retry in poll; extra short drain after DA1; high-contrast dim on light bg; :skin not in ? help.
Task 5: kind e2e passed (default_view, alias :web, guardrail deny ctrl-d, type-name restart: enter ignored until 'web' typed, :ctx *-b READONLY + light skin + ctrl-d refused, :ctx back restores, remembered ns shop in state.toml + restart opens shop, OSC11 white→light / #1e1e1e→dark / no answer→dark +~100ms, no garbage)
Final review: Needs fixes (0 C, 5 I, 20 M). I1 :ctx race; I2 connector readonly untested; I3 late OSC/DA1 reply garbage; I4 resources short/case names silently never match; I5 drain bypasses cordon deny.
Ruling: I4 — guardrail resources match the kind's plural, singular, kind name and short names, case-insensitively (CRDs aren't known at load, so normalizing at load can't be complete) — cost: a glob may match more than a user meant (safer direction).
Ruling: I5 — Drain also matches rules listing cordon — drain cordons first; rules must not be bypassed by the bigger action — cost: none.
Fix wave dispatched (opus) with I1-I5 + reviewer-recommended minors (FIX_BASE 07d9e57).
Fix wave: c21197d + 1abaab0 (late OSC 11 used). 539 tests.
Ruling: skin detection waits for the DA1 reply (every real terminal answers at once) up to a 1 s cap, instead of a flat 100 ms — keeps late replies out of the key reader and uses a slow OSC 11 answer — cost if wrong: a terminal answering neither query starts 1 s slower (set skin explicitly to avoid it).
Re-review: I2 I3 I5 + minors fixed; I1, I4 partial → N1 edit/shell collected in a batch run on the cluster installed later in that batch (pre-existing); N2 app ALIASES (sec, dp…) and group-qualified names not matched by guardrails.
Ruling: fix N1 and N2 now (one extra round beyond the single fix wave) — both are guardrail bypasses, small, and the user's brief puts safety first — cost: one more short review.
N-check: N1 N2 fixed (6d51003). 541 tests; kind e2e re-run green. STATE: M12 complete; PR #15 + release:minor.
