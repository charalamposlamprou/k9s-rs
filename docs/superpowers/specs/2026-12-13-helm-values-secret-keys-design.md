# Helm values: mask only what looks like a secret

Status: design (small change), requested by the user on 2026-12-13 ("for me only the apiKey and
password should be hidden"), after v0.43's strings-only masking hid env names, hosts, memory etc.

## Goals

Default masking in the values view (`v`, user and computed) and the values part of compare
(`D`), until `x`:
1. **By key name** (case-insensitive, after removing `-`, `_`, `.`; the key's own name, any
   depth). A key masked this way masks its whole subtree; within it numbers and strings are
   masked, booleans and `null` shown (`auth.enabled`, `automountServiceAccountToken: false`).
   - Exact: `password`, `passwd`, `pwd`, `pass`, `passphrase`, `secret`, `token`, `credential`,
     `credentials`, `apikey`, `accesskey`, `secretkey`, `privatekey`, `encryptionkey`,
     `clientsecret`, `auth`, `authorization`, `basicauth`, `dsn`, `connectionstring`, `cookie`,
     `salt`, `jwt`, `cert`, `certificate`, `tlskey`, `sshkey`, `securejsondata`, `masterkey`,
     `license`, `licensekey`, `appkey`, `servicekey`, `secretkeybase`, `sig`, `signature`.
   - Endings: `password`, `passwd`, `secret`, `token`, `apikey`, `accesskey`, `privatekey`,
     `credentials`, `connectionstring`, `secretkey`, `masterkey`, `signingkey`, `licensekey`,
     `fernetkey`, `hmackey`, `encryptionkey`, `sshkey`, `tlskey`, `routingkey`,
     `integrationkey`, `consumerkey`, `secretkeybase`, `bindpw`, `dsn` (`webserverSecretKey`,
     `scwSecretKey`, `secret_key_base`, `AWS_SECRET_KEY`, `sentryDsn`, `ldap.bindpw`).
   - Last word (split on camelCase and `-`, `_`, `.`): `pass`, `pwd`, `pw`, `password`,
     `passwords`, `passwd`, `secret`, `secrets`, `token`, `tokens`, `credential`, `credentials`
     (`adminPwd`, `DB_PASS`, `sasl.client.passwords`, `secrets:`); not `bypass`/`compass`.
   - Never: a bare `key`, `name`, `value`; a key starting with `existing` (it names an existing
     Secret: shown even under a secret ancestor such as `auth`); one ending in `pullSecrets`.
2. **Name/value pairs in lists:** in a list item with `name` and `value` (env style), `value` is
   masked when `name` matches rule 1 (`DB_PASSWORD`, `API_TOKEN`); `name` stays shown.
3. **By value shape, whatever the key** (a string is masked when any holds):
   - a PEM block (`-----BEGIN`); a JWT anywhere (`eyJ[\w-]+\.[\w-]+\.`); an htpasswd hash
     (`$2a$`/`$2b$`/`$2y$`, `$apr1$`, `$6$`);
   - a URL with a userinfo password (`scheme://user:pass@`); a Slack (`hooks.slack.com/services/`)
     or Discord (`/api/webhooks/`) webhook; a URL path segment of ≥ 20 of `[A-Za-z0-9_-]` with
     letters and digits mixed that isn't a dashed name (rule 3 last bullet);
   - the whole string `bearer|basic|token` + whitespace + ≥ 8 non-space characters;
   - a known prefix at the start, whatever the length (≥ 6 more characters): `glpat-`, `glrt-`,
     `ghp_`, `gho_`, `ghs_`, `xoxb-`, `xoxp-`, `xoxa-`, `sk-`, `hvs.`, `AKIA` + 12 `[A-Z0-9]`,
     and Rancher's `token-xxxxx:` + 20 alphanumerics;
   - **key–value scan**, multi-line too: `-{0,2}` + optional quote + key + optional quote +
     `\s*[:=]` (YAML, TOML, INI, HCL, JSON `"k": "v"`, `KEY=v`, `--flag=v`, and in URLs and
     connection strings after `?`, `&`, `;`) whose key passes rule 1, and whose value is not
     `true`/`false`/`null`/`~`/`""`; a value on the next lines masks unless that indented block
     only sets keys to those (`auth:` / `  enabled: true`). Also a `- name: <rule-1 name>` line
     followed by `value:`;
   - a **token**: the string with all whitespace removed (only when every whitespace-separated
     chunk but the last is ≥ 16 characters: wrapped base64, not a sentence) is ≥ 32 characters
     of `[A-Za-z0-9+/=_-]`, with letters and digits; `.`, `~`, `:` also allowed when it has
     upper case, lower case and digits and is neither a dotted host name
     (`^([A-Za-z0-9-]{1,63}\.)+[A-Za-z]{2,63}(:port)?$`) nor an image ref/path (a `/` segment
     containing `.`); without upper case it isn't a token when it's a **dashed name**: every
     `-` segment all letters or all digits, or a canonical 8-4-4-4-12 UUID.
4. Everything else is shown.
- Config `helm_values = "secrets"` (default, rules 1–3) | `"strings"` (v0.43: all strings
  masked, numbers/booleans/image references shown) | `"all"` (every leaf masked), top level and
  per `[[context]]`; shown in `:config` with its source.
- `x` reveals all as before; manifest Secret masking unchanged; notes masking unchanged.

## Anti-goals

- A secret under an unusual key name with an ordinary-looking value can show in the default
  mode — accepted by the user; documented, with `"strings"`/`"all"` for stricter contexts (e.g.
  prod at work).
- A token that is a bare lower-case UUID shows (indistinguishable from an ID).
- Key–value text that only mentions a secret-named key masks the whole string (e.g. a config
  with `password: ${DB_PASSWORD}`): over-masking is the safe side.

A `:config` change of `helm_values` applies to open values and compare views too.

## Approaches

- **Chosen:** key-name + value-shape detection by default, configurable stricter modes.
- Kept as config: strings-only (v0.43), all.
- Rejected: an allow-list of safe keys (the user wants the reverse: hide only secrets).
