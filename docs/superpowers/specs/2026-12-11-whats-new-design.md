# What's new, inside k9s-rs

Status: design (small project), approved by the user on 2026-12-11 ("ok do it").

## Why

After each `brew upgrade` the user asks what changed. Release pages only show install
instructions, and they want to see it **in the tool**.

## Goals

1. **`:whatsnew`** (alias `:changelog`) opens a document view (`what's new`) listing each
   version newest first, the running one marked `(current)`, each with short plain-language
   bullets. `/` search, `w` wrap, `esc` back. Offline: the notes are compiled into the binary.
2. **After an upgrade**, the first start shows one line (info flash, a few seconds):
   `updated to v0.38.0 — :whatsnew shows what changed`. Shown once per version; the last
   version seen is kept in `state.toml`. Not shown on a first-ever start (no previous version),
   nor on a downgrade.
3. **One source, everywhere:** `CHANGELOG.md` at the repo root (`## v0.38.0 — <title>` then
   `- ` bullets) is what the binary embeds, what cargo-dist uses for the GitHub release body,
   and what people read in the repo.
4. **Automatic per release:** every PR body has a `## What's new` section (user-facing
   bullets). The tag-on-merge workflow prepends `## <tag> — <PR title>` + those bullets to
   `CHANGELOG.md` in the same `release: vX.Y.Z` commit it already makes, so the tagged build
   embeds its own entry. A CI check fails a PR without a non-empty `## What's new` section,
   unless it has `release:skip`; it re-runs when the PR body is edited.
5. **Backfill** v0.30.0–v0.38.0 from the merged PRs (#48–#56) in plain user language; one
   closing line points to GitHub releases for earlier versions.

## Non-goals

- Fetching notes from the internet; showing notes for versions newer than the running one.
- Rewriting history before v0.30.

## Anti-goals

- No network call; no blocking at start; the notice never steals keys (any key works as usual).
- A missing or malformed `## What's new` never breaks a release silently: CI blocks the merge.

## Approaches

- **Chosen:** CHANGELOG.md embedded at build time + PR-body section copied by the release
  workflow; one text, three places.
- Rejected: fetching release notes from GitHub at runtime (network, offline/corporate laptops).
- Rejected: hand-editing CHANGELOG.md in each PR (merge conflicts between PRs, easy to forget).

## Left to the builder

Parsing CHANGELOG.md for the view (headings and bullets as is is fine); where in `state.toml`
the last-seen version lives; exact flash duration; the CI check's implementation (a small job
reading the event payload, `types: [opened, edited, synchronize, reopened, labeled, unlabeled]`).
