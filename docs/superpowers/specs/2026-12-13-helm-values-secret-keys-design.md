# Helm values: mask only what looks like a secret

Status: design (small change), requested by the user on 2026-12-13 ("for me only the apiKey and
password should be hidden"), after v0.43's strings-only masking hid env names, hosts, memory etc.

## Goals

Default masking in the values view (`v`, user and computed) and the values part of compare
(`D`), until `x`:
1. **By key name** (case-insensitive, after removing `-`, `_`, `.`; the key's own name, any
   depth): `password`, `passwd`, `pwd`, `pass`, `passphrase`, `secret`, `token`, `credential`,
   `credentials`, `apikey`, `accesskey`, `secretkey`, `privatekey`, `encryptionkey`,
   `clientsecret`, `auth`, `authorization`, `dsn`, `connectionstring`, `cookie`, `salt`, `jwt`,
   `cert`, `certificate`, `tlskey`, `sshkey`; and any key *ending* in one of
   `password|passwd|secret|token|apikey|accesskey|privatekey|credentials|connectionstring` (e.g.
   `dbPassword`, `adminPassword`, `githubToken`, `mongodbRootPassword`, `awsSecretAccessKey`).
   A key masked this way masks its whole subtree. A bare `key`, `name`, `value` is never masked
   by name alone.
2. **Name/value pairs in lists:** in a list item with `name` and `value` (env style), `value` is
   masked when `name` matches rule 1 (`DB_PASSWORD`, `API_TOKEN`); `name` stays shown.
3. **By value shape, whatever the key:** a string containing `-----BEGIN`, a JWT
   (`eyJ` + two dots), a URL with userinfo password (`scheme://user:pass@`), or a token-like
   string of ≥ 32 characters from `[A-Za-z0-9+/=_-]` with letters and digits mixed.
4. Everything else is shown.
- Config `helm_values = "secrets"` (default, rules 1–3) | `"strings"` (v0.43: all strings
  masked, numbers/booleans/image references shown) | `"all"` (every leaf masked), top level and
  per `[[context]]`; shown in `:config` with its source.
- `x` reveals all as before; manifest Secret masking unchanged; notes masking unchanged.

## Anti-goals

- A secret under an unusual key name with an ordinary-looking value can show in the default
  mode — accepted by the user; documented, with `"strings"`/`"all"` for stricter contexts (e.g.
  prod at work).

## Approaches

- **Chosen:** key-name + value-shape detection by default, configurable stricter modes.
- Kept as config: strings-only (v0.43), all.
- Rejected: an allow-list of safe keys (the user wants the reverse: hide only secrets).
