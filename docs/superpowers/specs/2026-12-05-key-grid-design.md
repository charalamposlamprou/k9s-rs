# Key grid: two rows, grouped, following the selected row

Status: design. Approach C was approved 2026-12-05 from browser mockups.

## Why

The hint bar is one line that trims by priority. At 100–120 columns a pods table shows about 8 of its ~20 keys, and the keys that change the cluster look like any other.

- **k9s** puts a key menu in a 5–6 row header that changes per view.
- **sofka** shows coloured hints in its header and footer, with a searchable `?`.

Neither groups keys by what they do, marks the keys that change the cluster, or follows the selected row.

## Goals

- Show about twice as many keys as today, for one extra row.
- Keys that change the cluster stand apart, in their own group and in red.
- The grid is stable, so muscle memory works. A few slots follow the selected row, so the right key for this row is always there: a failing pod, a node, a CronJob, a Deployment.
- The k9s-rs version sits at the bottom right.

## Non-goals and anti-goals

- No help popup or which-key; `?` stays the full reference.
- Not a k9s-style header menu.
- **Anti-goal:** columns that jump around as the cursor moves. Only the two designated slots may change.

## Approaches considered

- **A. Two-row grid, grouped.** Stable, about twice the keys. It doesn't adapt to the row.
- **B. One smarter line, following the row.** It adapts, but shows fewer keys.
- **C. A + B: grid with row-following slots (chosen).** It is as stable as A and as relevant as B, and costs one row.

## Design

```
<enter> open     </> filter   │ <X> explain  <l> logs     <y> yaml │ <e> edit     <^d> delete │ <?> all keys
<:> command      <^z> faults  │ <p> prev logs <s> shell   <d> desc │ <F> forward  <^k> kill   │ <q> quit      v0.11.1
```

- **Two rows** replace the one-line hint bar, below the breadcrumb line. The flash and progress lines stay above it, as today.
- **Four groups**, separated by a dim `│`. Each group fills its columns top to bottom, then left to right.
  1. **Move/find:** enter, `:`, `/`, `^z`, `esc` back when the stack is deeper than 1, `←→` when columns are hidden, and `J` owner.
  2. **Look:** logs, yaml, describe, explain, events, shell, `F` forward, `c` copy.
  3. **Change:** edit, delete, kill, scale, restart, cordon, drain, trigger, rollback. Keys and words are drawn in the error colour.
  4. **Help:** `?` all keys and `q` quit, always at the right end.
- **Row-following slots.** These are the first slot of *look* and the first slot of *change*:

  | Selected row | Look slot | Change slot |
  |---|---|---|
  | Failing pod (warn or error health) | `X explain`, with `p prev logs` next | — |
  | Node | — | `r drain`, with `u cordon` next |
  | CronJob | — | `t trigger` |
  | Deployment | — | `^l rollback`, with `s scale` / `r restart` next |

  The rest of the grid keeps its order. When the row changes, only these slots change.
- **Read-only.** The change group is replaced by one dim `read-only`. No red keys are offered.
- **Other views** use the same frame with their own groups:
  - **Logs.** Look: `f` follow, `t` timestamps, `w` wrap. Find: `/` filter, `!` warn+, `0–5` window, `G` newest.
  - **YAML/describe.** Find: `/` search, `n/N`. Look: `w` wrap, `F` fullscreen. Change: `e` edit when allowed, `x` reveal for Secrets.
  - **`:pf`.** Change: `^d` stop.
  - **`:ctx`.** Move: `enter` switch.
  - **`:config`.** Change: `e` edit.
- **Prompt, filter and overlays.** Row one shows that mode's hints, as today. Row two shows only the version.
- **Width.**
  - Below the width needed, columns give way from the right of each group, lowest priority first. Help (`?`, `q`) and the first column of each group stay.
  - Under 60 columns the grid falls back to today's single line.
  - The version is the last thing to go.
- **Compact mode (`ctrl-e`)** hides both rows, as it hides the hint bar today.
- **Version** `vX.Y.Z` sits at the bottom right, dim. It stays in the `?` title too.
- **Colour** never carries meaning alone. The change group is set apart by position and its `│`, and every change still asks for confirmation.

## Left to the builder

- The exact column widths.
- The priority order inside each group, within the rules above.
- How `F` sits in Look. It changes nothing in the cluster, so it isn't red.
