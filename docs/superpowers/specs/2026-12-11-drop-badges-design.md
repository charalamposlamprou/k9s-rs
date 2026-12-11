# Drop context badges

Status: design (small change), approved by the user on 2026-12-11 ("ok go").

## Why

The environment badges (guessed `PROD`/`STAGING`/`STG` tags from context names, their
red/amber/green colours, and the configured `badge`/`badge_color`) confuse the user, who saw
them guessed on a work laptop and in the `:ctx` picker, misaligned. The part they value is
read-only. Decision: remove badges entirely and leave everything else the same.

## Goals

- Remove every badge: the guess from the context name, the configured `badge`, and
  `badge_color`; from the header's context pill, the `:ctx` picker, and anywhere else a badge
  or environment colour appears (e.g. narrow-header shortening `STAGING` → `STG`).
- The context pill gets one neutral colour for every context (the skin's existing pill/accent
  style), no environment colouring.
- `:ctx` picker names line up in one column (follows from no badge column).
- Old config keys `badge` / `badge_color` (top level or in `[[context]]`) don't fail parsing:
  they're ignored, and `:config` shows one line `badge and badge_color are no longer used; you
  can remove them` when the file has them. The commented example config no longer mentions them.
- README: the badge paragraphs, the example keys and header description updated.

## Non-goals / unchanged

`alias`, `readonly` and the `READONLY` header marker, `skin`, `default_namespace`, guardrails,
the `:ctx` picker's other columns, `:config` otherwise, terminal title.

## Approaches

- Chosen: remove badges entirely (user's call).
- Considered and declined by the user: keep guessing but align; tags only where configured;
  replace tags with a read-only mark.

## Left to the builder

Which skin colour the neutral pill uses; how the ignored keys are detected (serde with the
fields kept as ignored options, or a pre-scan); snapshot updates.
