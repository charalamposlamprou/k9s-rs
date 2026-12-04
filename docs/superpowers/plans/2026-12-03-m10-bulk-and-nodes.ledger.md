# SDD ledger — plan: docs/superpowers/plans/2026-12-03-m10-bulk-and-nodes.md
Spec: docs/PLAN.md "M10: Bulk and node operations". Branch m10-bulk-and-nodes.

## Pre-flight scan
| Pair / task | Shared | Finding |
|---|---|---|
| T1 / T2 / T3 | src/cluster/* (new write methods), src/app/mod.rs write_action, src/app/overlay.rs Pending, src/tui/mod.rs executor | each adds disjoint methods/variants; all must use writable() in KubeCluster and the app readonly guard — ok in order |
| T1 delete signature change | all call sites (Effect::Delete executor, fake, disconnected) | T1 owns updating every call site — ok |
| T2 self | drain_plan pure + executor orchestration with retry deadline (paused time test) | ok |
| T3 self | job_from_cronjob / rollback_target pure | ok |
| T1 self | key encodings for ctrl-space/ctrl-\ | ok |
Scan clean.

## Progress
Task 1: dispatched (base 140f352)
INCIDENT: M9 Task 4 reviewer ran `git checkout 5d5e6e1` (detached); later M9 commits landed detached; PR #11 merged without 59dbbf9/f84d53a. Fixed by PR #12 (v0.4.1). M10 branch rebased onto it (plan 63c619a, Task 1 f0e1911; PLAN + ui help conflicts resolved; 354 tests, fmt, clippy clean). Prevention: push HEAD:refs/heads/<branch>, verify PR head == local HEAD before merge, reviewer prompts forbid checkout/switch/stash.
Task 1: implementer done (rebased commit f0e1911 on base 63c619a)
Task 1: complete (commits 63c619a..f0e1911, review clean)
Ruling: Task 1 minors 2 (document+test marks reset on rewatch) and 4 (gate marks to Resource tables) folded into Task 2 — cheap — cost: none.
Task 1: minor (deferred): summary wording adds plural/object name; batch-level timeout; ^z hint displaced at 100 cols.
Task 2: dispatched (base f0e1911)
Task 2: review 1 — Needs fixes: I1 drain result omits skipped pods; I2 capped concurrency starves later pods of retries.
Ruling: Task 2 minors (skip terminating pods; per-call evict timeout; singular wording; readonly test for r) folded in — cheap and user-visible — cost: none.
Task 2: minor (deferred): finished pods ignored rather than deleted (kubectl deletes them); silent drops on pod conversion.
Task 2: fix round 1/5 (5 addressed, 0 open; commits 0a5733a..2a2724d)
Task 2: complete (commits f0e1911..2a2724d, review clean)
Task 3: dispatched (base 2a2724d)
Task 3: complete (commits 2a2724d..24e62bf, review clean)
Task 3: minor (deferred): no executor test for Rollback/Trigger patch shape; long cronjob names lose the timestamp suffix; empty uid in owner ref.
STATE: Tasks 1-3 complete. NEXT: Task 4 kind e2e (cronjob shop/nightly-report seeded, web at rev 2 → rollback to rev 1 nginx:1.27; load pods for marks; drain+uncordon), whole-branch review (opus) + fix wave, PLAN M10 done, PR (push HEAD:refs/heads/m10-bulk-and-nodes, verify PR head == HEAD), merge release:minor. Then M11, M12 (plans drafted in docs? no — scratchpad: 2026-12-04-m11-port-forwards.md, 2026-12-04-m12-config-and-safety.md).
Task 4: kind e2e passed (bulk delete 5, kill, cordon/uncordon, drain 11 evicted + uncordon, trigger, rollback rev 2, readonly refuses all); seed adds cronjob nightly-report + svc/web; commit 64b6b20
Final review: dispatched (opus) on 9cfbe8c..64b6b20
Final review: Needs fixes (0 C, 2 I, 8 M). I1 plan crosses :ctx; I2 batch timeout. Fix wave dispatched (sonnet) with I1, I2, M1-M8 (FIX_BASE 64b6b20).
Ruling: keep deferred T1 summary wording, T2 finished pods, T2 conversion drops, T3 long cronjob names, T3 empty uid — reviewer triage agreed; harmless/documented — cost: cosmetic only.
Final review fix wave: a7d14ce (I1, I2, M1-M8). Re-review: all 10 fixed, no new Critical/Important. Kind re-run: drain (dialog lists pods, re-plans after cordon) and rollback (revision test op) pass.
STATE: M10 complete; PR + release:minor.
