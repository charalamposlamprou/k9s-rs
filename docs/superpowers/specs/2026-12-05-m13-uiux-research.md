> Note: milestones from M14 on were renumbered on 2026-12-05 (a header redesign became M14), so
> the numbers below are one lower than today's: wide columns M16, Xray M17, Pulses M18, Polish M15.

# M13: UI/UX research and gap table

Sources:
- **k9s:** its README and k9scli.io (commands, hotkeys, skins, config), plus the most-reacted
  `ux`/`enhancement` issues.
- **sofka:** github.com/nklmilojevic/sofka (README, docs/features.md, vs-k9s.md,
  architecture.md, keys.md, configuration.md).
- **k9s-rs:** our own screens, from the insta snapshots and the kind runs of M7–M12.

These are ideas only: no code, config formats or visuals are taken from either project.

## What k9s-rs does well already

- **Command prompt:** `:` with arguments in any order, history (`[` `]` `-`) and completion.
- **Filters:** `/` with regex, inverse, `-l` (label) and `-f` (fuzzy).
- **Triage:** `ctrl-z` faults only, `X` explain, `E` events.
- **Honest data:** stale watches show `⟳ reconnecting` and dimmed rows; logs resume after a
  reconnect.
- **Confirmations:** each one names its target and starts on Cancel. Guardrails, per-context
  read-only, and type-to-confirm.
- **Hint bar:** fits itself to the width by priority, and `?` lists everything.

## Where it falls short

1. **Keys are hard to discover.**
   - The hint bar is one line, so at 100 columns a pod table shows about 8 of its ~20 keys.
   - `?` is one long list: it doesn't open at the current view's keys and can't be searched.
2. **The status line does two jobs.**
   - The breadcrumb (`pods(shop) › logs …`) and flash messages share one line. A flash hides
     where you are, e.g. `deleted 5 pods` replaces `pods(load-00)`.
   - Errors and info differ only by colour.
3. **The cursor hides health.**
   - The selected row is drawn white-on-accent, so a red CrashLoopBackOff row looks like any
     other row while it's selected.
4. **Nothing marks what just changed.**
   - On a live table, a pod that restarts or a row that appears looks the same as one that
     has been sitting there for an hour.
5. **Long actions are silent until they end.**
   - A drain (up to 60 s), bulk deletes and restarts show nothing while they run.
   - The summary arrives at the end, so a slow action looks like a hung one.
6. **Loading and access states are thin.**
   - An empty table while the first list loads looks the same as a namespace with nothing
     in it, apart from `[…]` in the title.
   - Forbidden shows the raw API error text.
7. **There's no way to get more room.**
   - The header and two status lines are always on, and documents (YAML, describe, logs)
     can't go fullscreen.
8. **Which cluster you're on is easy to miss.**
   - The context name is plain text in the header. The only cue is `READONLY`, so prod and
     dev look the same.
   - The terminal title doesn't say where you are.
9. **Columns can be cut off.**
   - On a narrow terminal the right-hand columns are simply cut. There is no horizontal
     scroll and no sign that more exists.
10. **Logs:**
    - Scrolling up stops following silently.
    - There are no quick time windows (last 5 m, 1 h) and no warn/error filter.

## Gap table

Effort: S ≈ under half a day, M ≈ a day, L ≈ two or more.

| # | Idea | k9s | sofka | k9s-rs today | User value | Effort |
|---|---|---|---|---|---|---|
| 1 | Help opens at the current view's keys, searchable with `/` | `?` per view | yes, plus search and section jumps | one long list | high | S |
| 2 | Status line split: breadcrumb always visible; flash on its own line with a ✓ / ! / ✗ marker | crumbs line + flash | yes | shared line | high | S |
| 3 | Cursor keeps health colour (tinted bar, row text keeps red/amber) | no | `cursor = "tint"` | health hidden | high | S |
| 4 | Recent changes highlighted briefly (new row, status change) for a few seconds | delta colours | partly | none | high | M |
| 5 | Progress for long actions: `draining node-a… evicted 7/11, 2 refused (429)` with a spinner, live | little | drain progress | silent until done | high | M |
| 6 | Honest states: `loading pods…` with elapsed time; `no access: list pods in shop`; `-` for unknown vs `0` | splash only | yes | thin | med-high | S–M |
| 7 | Context badge: `[[context]] badge = "prod"` with a colour in the header; terminal title `k9s-rs: ctx/ns` | per-context skin | badge + title | plain text | med-high | S |
| 8 | Room: `ctrl-e` hides header and hint bar; `F` fullscreen for YAML/describe/logs/explain | header/crumbs toggles, `f` | compact + `F` | none | medium | S |
| 9 | Wide tables: horizontal scroll with NAME pinned, arrows in the title when columns are off-screen | no | yes | columns cut | medium | M |
| 10 | Logs: scrolling up pauses with a visible `paused · G to follow`; `0`–`5` time windows; `!` warn/error filter | partial | yes | silent pause | medium | M |

Not proposed, already planned or out of scope:
- **Wide columns** are M15.
- **Pulses and Xray** are M17 and M16.
- **Mouse** stays off. Both tools default it off so that terminal text selection keeps working.
- **Eleven skins** are out of scope: we have three, and per-context skins already exist.

## Recommendation

Build **1–8** as M13, in four tasks:
- **A:** 2, 7 and 8 (the frame: status line, badge and title, room toggles).
- **B:** 1 (help).
- **C:** 3 and 4 (the cursor tint and change highlights).
- **D:** 5 and 6 (progress, loading and access states).

Leave 9 and 10 as M13 follow-ups if time allows, or fold them into M14.

## Sketches (before → after)

Status line, after a bulk delete:

```
before:  deleted 5 pods                                   <0> all <1> load-00 …
         <:> command <?> help </> filter …
after:   pods(load-00)                                    <0> all <1> load-00 …
         ✓ deleted 5 pods
         <:> command <?> help </> filter …       (flash line only while a flash shows)
```

Header with a badge, cursor tint, and a recent change:

```
 k9s-rs  [PROD] READONLY  ctx prod-eu │ cluster … │ ns shop                   v0.8.0
╭ pods(shop)[3] ──────────────────────────────────────────────────────────────╮
│NAME↑        READY  STATUS             RESTARTS  AGE                         │
│▌web-crash   0/1    CrashLoopBackOff         12  3m   ← cursor: tint, text stays red
│ api-7f9c    1/1    Running                   1  3d
│ db-0        1/1    Running                   3  5h   ← restarted 2s ago: highlighted
```

A drain in progress:

```
 ⠹ draining node-a · evicted 7/11 · 2 refused (429), retrying · 14s
```
