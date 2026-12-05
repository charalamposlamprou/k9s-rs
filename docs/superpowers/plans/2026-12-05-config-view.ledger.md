# SDD ledger — plan: docs/superpowers/plans/2026-12-05-config-view.md
Branch config-view. Spec: conversation 2026-12-05 (approved).
Ruling: a readonly change in the file triggers SwitchContext(current) so the cluster client matches — reuses the generation-safe path — cost: views reload on that one change.
Ruling: editor works on a temp copy; the real file is replaced atomically only when it parses — a typo never breaks startup — cost: none.
## Progress
Task 1: dispatched (base 1441ef5)
Task 1: implementer done (55a6701); review + Task 2 dispatched in parallel
Task 1: review Approved; Important: explain re-implements settings_for precedence (drift risk) → final wave (derive values from settings_for + equality matrix test). Minors: picker-start placeholder explained; App::new cli_readonly default; fall-through tests for readonly/badge.
Task 2: done (1be84a8), 743 tests. Ruling: Task 2's per-task review folded into the whole-branch review (2 tasks, same files) — cost: one fewer gate; the final review is opus and covers it.
E2E (1be84a8): badge live ✓; invalid→discarded, file byte-identical ✓; readonly=true → READONLY + ctrl-d refused ✓; BUT readonly change reconnects → view/ns reset to pods(default), flash replaced. Ruling: replace the reconnect with Cluster::set_readonly(bool) applied in place (KubeCluster AtomicBool) — keeps the user's place — cost: a trait method.
Final review: Needs fixes (0 C, 2 I, 7 M): I1 readonly reconnect side effects; I2 explain drift. Fix wave dispatched (I1 via Cluster::set_readonly, I2 derive+matrix, M2-M8).
Fix wave: cc6e3a6 (757 tests). re-review + e2e rerun.
STATE: complete; PR #25 + release:minor
