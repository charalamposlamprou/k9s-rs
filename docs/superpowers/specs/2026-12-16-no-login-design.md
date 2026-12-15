# Credential failures: no login offer, the TUI always opens, retry by itself

Status: design (small change), asked for by the user on 2026-12-16: on a corporate laptop with
expired AWS credentials, `k9s-rs` failed with "… error retrieving credentials" and didn't open
the TUI; "don't offer to login, remove this option".

## Goals

1. **No login from k9s-rs.** Remove `L` (the credential-plugin login with the terminal, and the
   v0.50 `aws sso login`), and the startup login (v0.50 runs `aws sso login`, earlier versions
   gave a failing plugin the terminal). k9s-rs never runs a login command, never gives a
   credential plugin the terminal, and never prompts. Plugins always run quietly (as
   `interactiveMode: Never`, in memory).
2. **The TUI always opens.** A credential-plugin failure at startup (or on a `:ctx` switch, or
   when a token is due) is not fatal: k9s-rs opens/stays on the context with the header
   showing it can't connect and a persistent error line (until it connects):
   - AWS (`aws` plugin) whose profile is an SSO profile (the profile from `--profile` in the
     exec args, else `AWS_PROFILE` in its env, else `AWS_PROFILE` in k9s-rs's environment,
     else `default`; SSO when `~/.aws/config` — or `AWS_CONFIG_FILE` — has `sso_start_url` or
     `sso_session` in that profile section; the file is only read): `AWS credentials expired
     or missing: run aws sso login[ --profile P]`;
   - other AWS failures recognised as credentials (case-insensitive: "error retrieving
     credentials", "unable to locate credentials", "expiredtoken", "token has expired",
     "sso session", "error loading sso token", "the security token included in the request is
     expired", "could not load credentials"): `AWS credentials expired or missing: <first line
     of the plugin's message>`;
   - any other plugin failure: `credentials: <first line of the plugin's message>`.
3. **Retry by itself:** while the failure lasts, k9s-rs re-runs the plugin quietly every 10 s
   (no more often; a run is bounded as today); when it succeeds it connects (views kept on a
   reconnect, as v0.49), the error line clears, flash `✓ connected to <context>`.
4. `k9s-rs explain`: never logs in; on a credential failure it exits 2 with the same message.
5. README, help and the key grid: no `L`; the Credential plugins section says k9s-rs never
   logs in, shows what to run, and retries every 10 s.

## Non-goals

- No login of any kind; no reading AWS credentials or the SSO cache (only `~/.aws/config`'s
  profile sections, for the hint).

## Anti-goals

- Never exit at startup because of credentials; never run anything but the kubeconfig's own
  plugin, quietly.

## Approaches

- **Chosen:** show the fix, retry quietly.
- Rejected: keep `L` (the user doesn't want login offered); exit with the fix named (the user
  wants the TUI).

## Left to the builder

Removing the login code paths cleanly (Effect/AppEvent variants, executor takeover, tests),
where the 10 s retry lives (alongside the v0.49 follow/version retry, without doubling
requests), the header state, tests (startup failure → TUI opens with the message; SSO profile
detection from args/env/default with a temp AWS config; the message table; retry succeeds
after a fake `aws` starts working; no command other than the plugin ever runs).
