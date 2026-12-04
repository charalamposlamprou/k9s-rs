# M11: Port-Forwards Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Forward a pod's or service's port to localhost in the background, keep browsing, and manage forwards from `:pf`.

**Architecture:** A forward is a local `TcpListener` task owned by the executor; each accepted connection opens one API port-forward stream (through a new `Cluster::port_forward` returning a boxed duplex stream) and copies both ways. The executor reports forward state to the app as `AppEvent::Forwards(Vec<ForwardInfo>)`; `:pf` is a table built from that list. Picking ports and resolving a service to a pod are pure functions.

**Tech Stack:** Rust 2024, ratatui 0.30, kube 5 (`Api<Pod>::portforward`, feature `ws`), tokio (`net`).

**Spec:** `docs/PLAN.md`, section "M11: Port-forwards".

## Global Constraints

- `App::update` stays pure; Kubernetes only through `trait Cluster`; `FakeCluster::port_forward` returns an in-memory echo stream so forwarding is tested end to end without a cluster.
- Every behaviour change unit-tested; UI changes get insta snapshots.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean before each commit.
- `shift-f` on a pod or service: pick a declared port (a picker), then a local port (input pre-filled with the same number, or the number + 8000 below 1024); bind `127.0.0.1` only.
- Services resolve to a ready pod matching the selector; `targetPort` may be a number or a container port name; a service with no ready pod is an error flash.
- Forwards survive navigation; they stop on `:ctx` switch and on exit; `:pf` lists target, `local → remote`, connection count, state (`listening`, `error: …`); `ctrl-d` in `:pf` stops one (no confirmation: nothing in the cluster changes). The header shows `pf <n>` when any run.
- Allowed in read-only mode.

## Review Focus

- The local port is already in use: the input stays open with the bind error, nothing is added.
- The pod behind a forward is deleted: connections fail, the forward shows `error: …` in `:pf` and keeps listening (a new connection retries); it is not silently dropped.
- Many concurrent connections (e.g. a browser): each gets its own stream; one failing doesn't stop the listener.
- A container port declared without a name on a service whose `targetPort` is a name: resolution error, flashed.
- Stopping a forward closes the listener so the port is free again immediately.

---

### Task 1: Ports and resolution (pure)

**Files:** Create `src/model/ports.rs`. Test beside it.

**Interfaces:** `pub struct PortChoice { pub label: String, pub remote: u16 }`; `pub fn pod_ports(pod: &Pod) -> Vec<PortChoice>` (label `<container>/<name or number>/<protocol>`, TCP only); `pub fn service_ports(svc: &Service) -> Vec<(PortChoice, IntOrString)>`; `pub fn default_local(remote: u16) -> u16`; `pub fn resolve_service(svc: &Service, target: &IntOrString, pods: &[Pod]) -> Result<(String, u16), String>` (a ready pod's name and the container port).

- [ ] Tests for each, including named targetPort, numeric targetPort, no ready pod, UDP skipped, `default_local(80) == 8080`, `default_local(5432) == 5432`.
- [ ] Implement; commit `M11: port choices and service resolution`.

### Task 2: Forwarding engine

**Files:** Modify `src/cluster/*` (`port_forward`), create `src/tui/forward.rs`, modify `src/tui/mod.rs`, `Cargo.toml` (tokio `net`). Tests in `forward.rs`.

**Interfaces:** `Cluster::port_forward(&self, namespace: &str, pod: &str, port: u16) -> Result<Box<dyn AsyncReadWrite>, ClusterError>` where `pub trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}`; `pub struct ForwardInfo { pub id: u64, pub target: String, pub local: u16, pub remote: u16, pub connections: u64, pub state: ForwardState }`, `pub enum ForwardState { Listening, Error(String) }`; `pub async fn bind(local: u16) -> Result<TcpListener, String>`; `pub async fn serve(listener, cluster, namespace, pod, remote, id, report: impl Fn(ForwardInfo))`; `Effect::StartForward { namespace, pod, remote, local, target_label }`, `Effect::StopForward(u64)`, `AppEvent::Forwards(Vec<ForwardInfo>)`, `AppEvent::ForwardFailed(String)`.

- [ ] Tests (tokio): with `FakeCluster` echo streams, connect to the bound port, write `ping`, read `ping`; two concurrent connections; a failing `port_forward` marks the state `Error` and the listener keeps accepting; stopping releases the port (rebinding succeeds); a used port fails `bind` with a message.
- [ ] Implement; executor keeps forwards in a map, stops them on context switch and exit; commit `M11: forwarding engine`.

### Task 3: Keys, `:pf` view, header

**Files:** Modify `src/app/mod.rs`, `src/app/keymap.rs`, `src/app/command.rs` (`pf`), `src/app/overlay.rs` (port picker + local port input), `src/app/views.rs` (`TableMode::Forwards`), `src/ui/mod.rs` (header `pf <n>`, hints/help), `README.md`. Tests.

**Interfaces:** Consumes Task 1 and 2. `shift-f` on a pod → picker of `pod_ports` → input → `Effect::StartForward`; on a service → picker of `service_ports` → the app asks for a resolution (`Effect::ResolveService` → `AppEvent::ServiceResolved`) → input → `StartForward`.

- [ ] Tests: the pod flow; the service flow; `:pf` lists forwards from `AppEvent::Forwards`; `ctrl-d` in `:pf` → `StopForward(id)`; header snapshot with `pf 1`; works in read-only.
- [ ] Implement; commit `M11: port-forward keys and :pf`.

### Task 4: Verify on kind, document, ship

- [ ] On kind: `shift-f` on a `web` pod → 8080 → `curl -s localhost:8080` returns the nginx page while browsing `:deploy`; `shift-f` on a service (seed `svc/web`) → `curl`; `:pf` shows both with connection counts; `ctrl-d` stops one and `curl` then fails to connect; `:ctx` switch stops all.
- [ ] README, PLAN.md M11 notes; verification; whole-branch review; PR; merge; check release and formula; mark done.
