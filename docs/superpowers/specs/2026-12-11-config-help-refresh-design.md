# Keep the config file's help comments current

Status: design (small change), approved by the user on 2026-12-11 ("do both").

## Why

The commented help at the top of `config.toml` is written once, when the file is created,
and never updated. After v0.36 the user's file still documents `badge`/`badge_color`, which
no longer exist. Separately, the built-in template itself is out of date: its guardrail
action list lacks `promote abort retry`, and it doesn't explain the match rules.

## Goals

1. **Template fix:** the guardrail action list names every action
   (`delete kill edit shell scale restart cordon drain trigger rollback refresh sync
   terminate promote abort retry`), generated or tested against the real action list so it
   can't drift again; the `[[context]]` help explains the pattern rules (`*` any text, `?` one
   character, whole name, case-sensitive) and that the first matching section that sets a key
   wins, so exceptions go first (example: `*preprod*` → `readonly = false` before
   `*prod*` → `readonly = true`). No `badge`/`badge_color` anywhere.
2. **Refresh on edit:** when `e` (in `:config`) opens the file, if the file starts with a help
   block that is **exactly** one k9s-rs wrote at an earlier version, the editor's copy has that
   block replaced by the current template. Everything after it (the user's settings and their
   own comments) is untouched, byte for byte. When that edit is saved, the message says so:
   `config saved; its help comments were updated`. Quitting without saving changes nothing on
   disk.

## Non-goals

- Rewriting or reformatting any setting, or comments the user wrote.
- Refreshing on startup or in the background (only when the user opens the file with `e`).

## Anti-goals

- Never touch a help block the user has edited: no exact match → no change.
- Never lose content: the result is the current template followed by the untouched rest.

## Approach (my call)

Keep a list of every past template text (from git history of `src/config.rs`) in the code.
The file's leading block matches if the file begins with one of them, character for
character (newline normalisation only). Rejected: sentinel markers (old files have none);
fuzzy matching (could swallow the user's own comments).

## Left to the builder

Where the past templates live (a `const` array or a data file), how the match tolerates
CRLF, tests: each past template + user settings → refreshed; edited block → untouched;
current template → no change and no message; save message; the existing atomic-save path
unchanged.
