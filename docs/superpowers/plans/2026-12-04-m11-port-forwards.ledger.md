# SDD ledger — plan: docs/superpowers/plans/2026-12-04-m11-port-forwards.md
Spec: docs/PLAN.md "M11: Port-forwards". Branch m11-port-forwards (from main 7cc1618, v0.5.0).

## Pre-flight scan
| Pair / task | Shared | Finding |
|---|---|---|
| T1 / T3 | model/ports.rs consumed by T3 pickers | interface fixed in plan — ok |
| T2 / T3 | Effect::StartForward/StopForward, AppEvent::Forwards/ForwardFailed | T2 defines variants + executor; T3 wires keys — ok in order |
| T2 Cluster trait | port_forward added to KubeCluster, FakeCluster (echo), Disconnected | T2 owns all impls — ok |
| T3 keymap | shift-f = Char('F'); no existing binding (f = follow, ctrl-f = page down) | ok |
| Review Focus "bind error keeps the input open" | needs bind before StartForward is accepted: T2 reports ForwardFailed, T3 keeps the input | Ruling below |
Ruling: the local-port input closes on enter and a bind failure comes back as AppEvent::ForwardFailed which reopens the input pre-filled with the error shown — simpler than a synchronous bind from a pure App — cost if wrong: one extra keypress to retry.
Scan done.

## Progress
Task 1: dispatched (base 59f226f)
Task 1: implementer done (1a3ca35); concern: tests written with impl; named targetPort only on first ready pod
Task 1: complete (commits 59f226f..1a3ca35, review clean)
Task 1: minor (deferred): min_by_key clones; out-of-range ports dropped silently; caller must pass only the service's namespace pods (carry to T3).
Task 2: dispatched (base 1a3ca35)
Ruling: ForwardInfo/ForwardState live in src/model/ports.rs (not tui/forward.rs) so App (pure) doesn't import from tui — cost if wrong: a file move.
Ruling: ForwardInfo.connections = currently open connections (not total) — what a user checks ("is my browser still connected") — cost if wrong: one counter.
Ruling: a successful new connection after an error sets the state back to Listening — the plan says a new connection retries — cost: none.
Task 2: implementer done (ef58505); bind sync (bind_now), serve takes target; port frees on next poll after abort
Task 2: review 1 — Approved w/ Important 1 (pod-side errors via take_error never surfaced); fix round 1/5 dispatched (I1, M2, M3, M4)
Task 2: fix round 1/5 (4 addressed, 0 open; commits ef58505..8d5cef1); re-review clean
Task 2: complete (commits 1a3ca35..8d5cef1, review clean)
Task 2: minor (deferred): late pod error can overwrite a newer Listening; io::ErrorKind::Other heuristic; Start in same batch as Stop may find port taken.
Ruling: a pod with no declared TCP ports asks for the remote port in an input (then the local port) — `kubectl create deployment` pods (our seed's web) declare none, and kubectl port-forward allows any port — cost if wrong: an extra prompt.
Ruling: one port → skip the picker — fewer keystrokes — cost: none.
Ruling: forward choices come from the executor (Effect::PlanForward → AppEvent, stamped with the context and dropped if stale or a dialog is open, like M10 plans) since App has rows, not full objects — cost: one round trip.
Ruling: a bind failure (ForwardFailed) reopens the local-port input pre-filled, with the error shown — Review Focus "the input stays open with the bind error" — cost: none.
Task 3: dispatched (base 8d5cef1)
Task 3: implementer done (98de7bb); concerns: F hint low priority; help test rows 30; two GETs per svc forward
Task 3: complete (commits 8d5cef1..98de7bb, review clean)
Task 3: minor (deferred to final wave): pending_forward not cleared on :ctx; empty :pf TARGET col width; F hint only wide; container F offers pod ports; svc fetched twice.
Task 4: kind e2e passed (pod fwd no-ports→remote 80→8080 curl nginx while on :deploy; svc fwd bind error on 8080 reopens input → 8081 curl nginx; :pf lists both; ctrl-d stops, port freed (18080 lsof 0, curl exit 7); :ctx stops all (curl exit 7)). Note: Docker Desktop holds *:8080 on this Mac.
Final review: Ready to merge (0 C, 0 I, 9 M). Fix wave (sonnet) for m1 doc, m3 svc label names pod, m8b test, m4 help at 80x24, m7 empty :pf header (FIX_BASE a3bfe81).
Ruling: accept m2 (half-close reply lost: kube-client 5 behaviour), m5/m6/m9 ledger minors — reviewer triage; not reachable by curl/browsers/psql — cost if wrong: a niche client misbehaves through a forward.
Fix wave: 080bff1; re-review all 5 fixed, nothing new. STATE: M11 complete; PR #14 + release:minor.
