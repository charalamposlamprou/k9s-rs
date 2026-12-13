# Helm values: mask what can be secret, show the rest

Status: design (small change); the user asked to "check and improve it" (2026-12-13), delegating
the choice after seeing options A/B/C.

## Why

v0.42.0 masks every Helm values leaf, so harmless settings (`replicas: 3`) are hidden and, worse,
the most common upgrade change — an image tag — reads `•••• → ••••` in `D`. Checked: k9s shows
values entirely in clear (Helm's GetValues); sofka 0.28.6 has no values view. k9s-rs keeps its
stricter default but stops hiding what can't be secret.

## Goals

In the values view (`v`, user and computed) and the values part of compare (`D`), until `x`:
- **Shown:** numbers, booleans and null; strings at keys `tag`, `repository`, `registry`,
  `digest`, `pullPolicy` whose parent key is `image` or ends in `image`/`Image`
  (e.g. `image.tag`, `redis.image.repository`, `sidecarImage.tag`); top-level `nameOverride`
  and `fullnameOverride`.
- **Masked `••••`:** every other string (incl. multi-line), at any depth, in lists too.
- `x` reveals everything as before; manifest Secret masking and notes masking unchanged.

## Non-goals / anti-goals

- No key-name heuristics for secrets (names vary too much); no allow-list beyond the image
  reference keys above. A numeric secret (e.g. a PIN) would show — accepted, documented.

## Approaches

- **Chosen:** A (mask strings only) + the narrow image-reference exception.
- B (a broader allow-list of "safe" keys): more to maintain, odd chart layouts could leak.
- C (mask by secret-looking key names): leaks anything named unusually.
