# M19 Helm inspector (read-only)

Status: design (small project), approved by the user on 2026-12-13 ("proceed with your initial
plan" = read-only; no rollback/uninstall).

## Why

Helm releases are common at work; `:helm` (v0.35) lists releases and their revisions. To find
what broke after an upgrade the user needs what Helm actually deployed, the notes, the values,
and what changed between revisions — inside k9s-rs.

## Goals

In a release's history view (`:helm`, `enter`/`h` on a release), on the selected revision:
1. **`m` manifest:** a YAML document view of every object Helm deployed for that revision.
   Secret objects in it have `data`/`stringData` values masked (`••••`), as k9s-rs's Secret YAML;
   `x` reveals them in that view.
2. **`n` notes:** the chart's rendered notes (`info.notes`); `(no notes)` when empty.
3. **`v` values:** the user-supplied values (`config`) as YAML with structure visible and every
   leaf value masked `••••` until `x`; `a` toggles to the computed values (chart defaults
   `chart.values` deep-merged with the user values, user wins), masked the same way.
4. **`D` compare:** the selected revision against the previous one (by revision number), or two
   revisions marked with `space`: a document with a Values section (path-level `-`/`+` lines,
   masked unless `x`) and a Manifest section (per object `Kind ns/name`: `added`, `removed`, or
   line diff of its YAML; Secret data masked). No changes → `No differences.`
5. All four are document views (`/` search, `w` wrap, `esc` back); `r` re-reads.

## Non-goals

- Rollback, uninstall, upgrade (use `helm`; k9s-rs has no native Helm actions).
- Hooks, tests, chart files other than values; releases not stored as Secrets/ConfigMaps.

## Anti-goals

- **No secret leaks:** a revision's record is decoded only when one of these views opens, kept
  only while that view is open, never logged (not even at debug), and never in `Debug` output.
  Values and Secret data are masked by default; `x` reveals only in the current view; leaving the
  view hides them again.
- No network beyond reading the release's record(s) (one get each, 5 s).

## Approaches

- **Chosen:** decode the release record natively (as v0.35 already does for metadata) and render
  manifest, notes, values and diffs in k9s-rs, masked by default.
- Rejected: shelling out to `helm get` (needs the CLI and same credentials); unmasked values
  (breaks the never-show-secrets-by-default rule); diffing whole release records (noise).

## Left to the builder

Masking representation in YAML (keep keys, replace scalars), how `a`/`x` interact (both
toggles, independent), diff algorithm for values (flattened paths) and manifests (split the
multi-doc YAML, key by apiVersion/kind/ns/name), key grid/help/README, tests with a planted
secret in values and in a manifest Secret that must never appear masked-off or in logs/Debug.
