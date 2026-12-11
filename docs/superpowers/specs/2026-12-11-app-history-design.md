# Argo CD app history: what was deployed and when

Status: design. Approach A chosen by the user on 2026-12-11.

## Why

When something breaks, the user wants to know what was deployed just before, and when,
to find what broke. Argo CD records each successful sync in the Application's
`status.history` (revision, start and end time, who started it, source), last 10 by
default. k9s-rs shows none of it today.

## Goals

1. **`h` on an Application** (in the Applications table, an app's resources view, and an
   app's explain) opens its deploy history as a pushed table view, breadcrumb
   `applications(argocd) › microservice-a › history`, `esc` back. Newest first. Columns:
   - DEPLOYED: how long ago it finished (`deployedAt`), live age;
   - REVISION: short SHA (7) or the tag/chart version as is; multi-source: first `+N`;
   - BY: `automated`, the username, or `-`;
   - TOOK: `deployedAt − deployStartedAt` (`13s`, `2m`), `-` if unknown;
   - SOURCE: `<path or chart> @ <targetRevision>`; multi-source: the first, then `+N`.
   The view follows the watched Application: a new deploy appears on top without reopening.
2. **Links, no login:** in the history view, `c` copies the **compare link** between the
   selected deploy and the one before it (GitHub `<repo>/compare/<old>...<new>`, GitLab
   `<repo>/-/compare/<old>...<new>`); on the oldest row, or when the two revisions are the
   same, the commit link. `C` copies the commit link (`<repo>/commit/<sha>`, GitLab
   `<repo>/-/commit/<sha>`). The link is also shown in the message, as `c` does today.
3. **Explain line:** when an app is not fine (anything other than the healthy "No problems
   found" case), its explain gets an info line that doesn't count:
   `last deploy 12m ago at 75e500a (before: 3b2c1d0, 2h ago)`; with one entry the
   `(before: …)` part is left out; with none, no line.

## Non-goals

- Rollback, and anything that writes.
- Commit messages and authors (they live in git; that needs Argo CD's API or git access).
- Diff (a later project, needs Argo CD login).
- Failed syncs in the list (Argo CD doesn't record them in history; the current last-sync
  state already shows a failure).

## Anti-goals

- No network calls beyond the already-watched Application; no git or Argo CD API.
- Never a wrong link: only build links for repo URLs recognised as GitHub or GitLab
  (https or `git@host:org/repo(.git)` forms, including self-hosted GitLab when the URL
  contains `gitlab`); otherwise `c`/`C` copy the plain revision and say
  `no web link for <repo host>`. Helm chart sources (`chart` set): copy the chart version,
  no link.

## Constraints

- Architecture as everywhere: `App::update` pure, tests with FakeCluster, `src/model`
  imports nothing from `app`; Argo CD v2.x `status.history` shape (`id`, `revision` or
  `revisions[]`, `deployedAt`, `deployStartedAt`, `initiatedBy{username|automated}`,
  `source` or `sources[]`).
- Read-only safe: works the same with `--readonly`.

## Approaches

- **A, chosen:** a history view on `h`, with copyable compare/commit links, plus one
  explain line for unhealthy apps.
- B: history only as an explain section; not scrollable or selectable, no per-row links.
- C: a LAST DEPLOY column in the Applications table; too thin to say what changed (could
  be added later on top of A).

## Decided (my calls, recorded)

1. `h` is unbound today; it opens history only on Applications (elsewhere it does nothing).
2. In the history view `c`/`C` replace "copy name"/"sort by CPU", which mean nothing there.
3. Empty history: the view opens with `no deploys recorded yet` in place of rows.
4. Remote apps (deploying to another cluster): history works the same (it's on the
   Application), links too.
5. Rows have no health colour; the newest row is the current deploy only if it matches
   `status.sync.revision`, otherwise nothing is marked (no guessing).
6. **"The one before"** (for `c` and the explain line's `before:`) is the previous entry with
   a *different* revision. Re-syncs of the same revision (manual, self-heal) stay listed as
   real deploys, but are skipped when looking for what changed. No different earlier
   revision → the commit link, and no `(before: …)`.
7. **Compare links only within one repo:** both entries' (first) source must have the same
   `repoURL`; otherwise `c` copies the commit link. Multi-source apps use the first source.
8. **Hosts recognised:** a host containing `github` (github.com and GitHub Enterprise) or
   `gitlab` (gitlab.com and self-hosted). URL forms: `https://host/org/repo(.git)`,
   `git@host:org/repo(.git)`, `ssh://git@host(:port)/org/repo(.git)`; credentials in the URL
   are stripped; GitLab subgroups are kept whole. Anything else → plain revision and
   `no web link for <host>`.
9. **Revisions:** a 40-hex revision is a commit SHA, shown as its first 7. Tags and branch
   names are shown and linked as given (`/commit/<tag>` and compares resolve on both
   hosts). Chart versions and OCI digests (`sha256:…`) get no link.
10. **Order:** `status.history` is stored oldest first; the view sorts by `id`, newest first.
11. **DEPLOYED** is when the sync finished (`deployedAt`), not when workloads became
    healthy; the README says so.
12. **Explain line:** read from the Application's own `status.history` (explain already
    has the object); "not fine" is exactly the existing condition under which explain does
    not print "No problems found".

## Left to the builder

- How the view is fed (re-projected from the watched Application, as the resources view).
- Column widths, the key grid and `?` help lines within the existing rules.
- Tests: projection from real `status.history` JSON (single, multi-source, chart, manual
  sync with username), link building for each URL form and the unknown-host case, the
  explain line (0, 1, several entries; healthy app → no line), keys in all three places.
