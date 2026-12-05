# Header redesign: where you are on the left, state on the right

Status: design, waiting for approval. Approach B was chosen on 2026-12-05.

## Why

The header today is `k9s-rs  ctx X │ cluster X │ user X │ k8s v1.33.1 │ ns all … v0.9.1`.

On most kubeconfigs (kind, minikube, EKS, GKE) the cluster and the user carry the same name as the context, so the same long name appears three times. The namespace, which you need constantly, is pushed to the end. Production looks just like dev unless a badge has been configured. Nothing shows that the connection is live.

The header has one job above all others: before you press a key that changes something, it must be unmistakable which cluster and namespace you are in.

## Goals

- Context and namespace are always visible, in the same place, at any width from 40 columns up.
- Production is unmistakable at a glance: it gets a colour *and* a word, because meaning never depends on colour alone.
- Long context names become short, readable aliases. The full name stays one key away.
- The line shows the state that matters: whether the connection is live, read-only, and port-forwards.
- Nothing repeats.

## Non-goals and anti-goals

- No CPU or memory figures. They belong in pulses (M17).
- No multi-line header and no key menu. Keys live in `?` and the hint bar.
- **Anti-goal:** prod and non-prod looking alike. If a design makes them look the same in a quick glance, it has failed, however clean it is.

## Approaches considered

- **A. Clean one line.** Today's text with the duplicates removed and a connection dot added. It is the smallest change, but it is still text you have to read to know where you are.
- **B. Two zones (chosen).**
  - Left: a coloured context pill and a namespace pill.
  - Right: the state.
  - It reads in order of importance, is unmistakable for prod, and degrades well.
- **C. No header.** The cluster and namespace move into the table frame's colour and title. This gives the most room, but it is the easiest to stop noticing, which is the worst failure for a tool that deletes things.

## Design

```
 PROD payments-eu  payments                     ● live  READONLY  pf 2  ops-readonly  k8s 1.31
 local  all                                                                  ● live   k8s 1.33
 local  all                                                     ⟳ reconnecting 12s    k8s 1.33
```

### Left zone: where you are

**Context pill:** ` <TAG> <alias> `, drawn on the environment colour.

- **Alias.** In order:
  1. The `alias` set in a matching `[[context]]` section (a new key).
  2. A built-in short form of a well-known long name:
     - EKS `arn:aws:eks:<region>:<account>:cluster/<name>` → `<name>`
     - GKE `gke_<project>_<location>_<name>` → `<name>`
     - kind `kind-<name>` → `<name>`
  3. The context name itself.
- **Environment.** In order:
  1. `badge` and `badge_color` from config. These already exist; `badge` becomes the TAG.
  2. Otherwise a guess from the context name:
     - `prod` or `prd` gives TAG `PROD`, red.
     - `stag` or `stg` gives TAG `STAGING`, amber.
     - `dev`, `local`, `kind-`, `minikube`, `docker-desktop` or `k3d-` give green with no TAG.
     - Anything else is neutral, with no TAG.
  - Matching is case-insensitive and whole-word-ish: it looks for these words between `-`, `_`, `.` and `/`, so it never fires on substrings such as `product`.
  - The guess can be turned off with `badge = ""`.

**Namespace pill:** ` <ns> `, or ` all `, in a neutral emphasis.

### Right zone: state

The fields appear in this order:

1. **Connection:**
   - `● live`, accent colour;
   - `⟳ reconnecting <age>`, amber, when the current view's watch is reconnecting;
   - `✗ unreachable`, red, when every watch has failed (this is today's rule).
2. **`READONLY`**, amber, when set.
3. **`pf <n>`**, when there are port-forwards.
4. **Identity extras**, shown only when they differ from the context name:
   - `user <name>`;
   - `cluster <name>`, shortened the same way as the alias.
5. **`k8s <major>.<minor>`**, dim.

### Narrow terminals

As the line runs out of room, things give way in this order:

1. The k8s version.
2. The cluster, then the user.
3. `pf` shrinks to just the number.
4. The words drop to symbols: `● live` → `●`, and `⟳ reconnecting 12s` → `⟳ 12s`.
5. The alias is cut from the left with `…`, down to 12 cells.
6. The TAG shortens: `STAGING` → `STG`.

These never go:

- the context pill (including `PROD`);
- the namespace pill;
- `READONLY`;
- the connection symbol.

The aim is to fit from 40 columns up.

### Moved or removed

- The ` k9s-rs ` brand block is removed. The context pill takes its place.
- The k9s-rs version moves to the `?` help title (`keys · k9s-rs 0.10.0`) and stays in `--version`.
- The terminal title stays `k9s-rs: <ctx>/<ns>`. It uses the alias, so the tab label is short too.

### Elsewhere

- **`:ctx` picker:** each row shows its pill (alias, TAG, colour) next to the full context name, so you see what you're switching into before you switch.
- **Skins:** pill colours are defined per palette (dark, light, high-contrast). High-contrast uses the basic colours plus bold, and its TAG text is enough on its own.

## Constraints

- `App::update` stays pure. The connection state comes from the existing `WatchHealth`.
- The config schema stays our own. The only addition is `alias` in `[[context]]`. `badge` and `badge_color` keep their current meaning.
- Existing header snapshots will change on purpose. They are reviewed as before/after pairs.

## Left to the builder

- Exact cell widths and the colour values per palette, within the rules above.
- How the left and right zones share space when both are long: the left keeps priority.
